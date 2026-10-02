import { threadKinds, parentThreadIds, normalizeThreadHierarchy, validThreadHierarchy } from "./thread-hierarchy.mjs";
import { withPrimaryBrief, primaryArtifacts, currentBrief } from "./primary-artifacts.mjs";
import { saveArtifactDraft } from "./artifact-edits.mjs";
import { validateLifecycle, updateLifecycle } from "./lifecycle.mjs";
import { jobsFor, collectSignoff, clearSignoffs, validJobs } from "./jobs.mjs";
import {
  emptyRecords,
  recordTransition,
  migrateRecords,
  validRecords,
} from "./records.mjs";
const phases = ["discovery", "building", "prototype", "review", "released"];
const stages = {
  discovery: "Shape the idea",
  building: "Ready to preview",
  prototype: "Review the prototype",
  review: "Release review",
  released: "Released in demo",
};
const clean = (value) =>
  typeof value === "string" && value.trim().length > 0 && value.length <= 4000;
export function createThread(idea, id, options = {}) {
  const kind = options.threadKind ?? "work";
  const parents = parentThreadIds(options);
  if (!threadKinds.includes(kind) || (!Array.isArray(parents) || new Set(parents).size !== parents.length || parents.some(parent => !clean(parent) || parent === id) || (kind === "goal" && parents.length) || (kind === "initiative" && parents.length > 1)))
    throw new Error("Invalid thread grouping.");
  if (!clean(idea) || !clean(id))
    throw new Error("Add an idea to start a thread.");
  return describe(withPrimaryBrief({
    id,
    threadKind: kind,
    parentThreadIds: [...parents],
    title: idea.trim().slice(0, 85),
    brief: idea.trim(),
    members: [{ id: "owner", name: "You", role: "owner" }],
    phase: "discovery",
    revision: 0,
    approvedRevision: null,
    feedback: "",
    records: emptyRecords(),
    previewKind: "ideas",
    messages: [
      { author: "You", text: idea.trim() },
      {
        author: "Discovery · demo",
        text: "Who is this for, and what would make the first version useful?",
      },
    ],
  }));
}
function describe(t) {
  return {
    ...t,
    project: "Thread",
    stage: stages[t.phase],
    state:
      t.phase === "released"
        ? "Done"
        : t.phase === "building"
          ? "Working"
          : "Needs you",
    summary: t.brief.slice(0, 100),
    age: "Now",
  };
}
export function transition(thread, action, actor, value = "") {
  let prepared = withPrimaryBrief(thread);
  if (thread.phase === "discovery" && ["message", "build"].includes(action)) {
    const brief = currentBrief(prepared);
    if (!clean(brief.body)) throw new Error("Add a brief of up to 4,000 characters before continuing.");
    prepared = { ...prepared, brief: brief.body };
  }
  if (action === "release" && jobsFor(thread).secondApprover) {
    prepared = collectSignoff(thread, actor);
    if (prepared.jobs.signoffs.length < 2) return prepared;
  }
  let next = applyTransition(prepared, action, actor, value);
  if (action === "message" && thread.phase === "discovery") {
    const brief = currentBrief(prepared);
    const content = brief.document?.content || brief.body.split("\n").map(text => ({type: "paragraph", ...(text ? {content: [{type: "text", text}]} : {})}));
    next = saveArtifactDraft(next, primaryArtifacts(prepared)[0].id, {
      title: brief.title, body: next.brief,
      document: {type: "doc", content: [...content, {type: "paragraph", content: [{type: "text", text: value.trim()}]}]},
    });
  }
  if (thread.lifecycle && next.revision > thread.revision) next = updateLifecycle(next, {type: "version/create", description: value || next.brief});
  return recordTransition(
    prepared,
    action === "message" && ["discovery", "prototype", "review"].includes(thread.phase) ? clearSignoffs(next) : next,
    action,
    actor,
  );
}
function applyTransition(thread, action, actor, value = "") {
  const participant = thread.members.find((member) => member.id === actor);
  if (!participant) throw new Error("Choose a demo participant.");
  if (thread.messages.length > 496)
    throw new Error(
      "This demo thread has reached its conversation limit. Start another thread.",
    );
  const author = participant.name;
  const reviewers = thread.members.filter(
    (member) => member.role === "reviewer",
  );
  const add = (t, text) =>
    describe({
      ...t,
      messages: [...t.messages, { author: "System · demo", text }],
    });
  if (action === "message") {
    if (!clean(value)) throw new Error("Enter a message.");
    const t = {
      ...thread,
      messages: [...thread.messages, { author, text: value.trim() }],
    };
    if (["building", "released"].includes(t.phase)) return t;
    if (t.phase === "discovery") {
      const brief = `${t.brief}\n${value.trim()}`;
      if (brief.length > 4000)
        throw new Error(
          "The brief has reached its 4,000-character limit. Shorten this message before sending.",
        );
      return add(
        { ...t, brief },
        "Added to the brief. Keep discussing, or build the first prototype.",
      );
    }
    return add(
      {
        ...t,
        phase: "prototype",
        revision: t.revision + 1,
        approvedRevision: null,
        feedback: value.trim(),
      },
      "Feedback saved for the next version. The sample records your request; its behavior is unchanged.",
    );
  }
  if (action === "build" && thread.phase === "discovery" && actor === "owner")
    return add(
      { ...thread, phase: "building" },
      "Brief agreed. Open Prototype to try the sample.",
    );
  if (action === "complete" && thread.phase === "building")
    return add(
      { ...thread, phase: "prototype", revision: 1 },
      "Prototype ready. Try it, leave feedback, or review the release.",
    );
  if (
    action === "review" &&
    (thread.phase === "prototype" ||
      (thread.phase === "review" &&
        thread.records?.migrated &&
        !thread.records.approvals.length))
  )
    return add(
      { ...thread, phase: "review", approvedRevision: thread.revision },
      `Revision ${thread.revision} is ready for release review.${reviewers.length ? ` ${reviewers.map((member) => member.name).join(" or ")} must approve this release.` : ""}`,
    );
  if (
    action === "release" &&
    thread.phase === "review" &&
    thread.approvedRevision === thread.revision &&
    (jobsFor(thread).secondApprover
      ? jobsFor(thread).signoffs.length === 2
      : reviewers.length
        ? participant.role === "reviewer"
        : participant.role === "owner")
  )
    return add(
      { ...thread, phase: "released" },
      `Revision ${thread.revision} approved by ${author}. Demo release complete. Nothing was deployed.`,
    );
  throw new Error(
    "This action is not available for this participant or revision.",
  );
}
export function encode(threads) {
  const raw = JSON.stringify({ version: 3, threads });
  if (!decode(raw))
    throw new Error(
      "Cannot save this change: the demo storage or thread limit has been reached. Your previous work is unchanged.",
    );
  return raw;
}
export function decode(raw) {
  try {
    if (typeof raw !== "string" || raw.length > 2000000) return null;
    const data = JSON.parse(raw);
    if (
      ![1, 2, 3].includes(data.version) ||
      !Array.isArray(data.threads) ||
      !data.threads.length ||
      data.threads.length > 100
    )
      return null;
    const normalized = data.threads.map((t) => {
      if (!t || typeof t !== "object") return t;
      const { scope, ...rest } = t;
      if (
        data.version === 1 &&
        !t.members &&
        ["Team", "Individual"].includes(scope)
      ) {
        return {
          ...rest,
          members: [
            { id: "owner", name: "You", role: "owner" },
            ...(scope === "Team"
              ? [{ id: "reviewer", name: "Sam", role: "reviewer" }]
              : []),
          ],
        };
      }
      return rest;
    });
    if (
      !normalized.every(
        (t) =>
          t &&
          clean(t.id) &&
          clean(t.title) &&
          clean(t.brief) &&
          validMembers(t.members) &&
          phases.includes(t.phase) &&
          Number.isSafeInteger(t.revision) &&
          t.revision >= 0 &&
          (t.approvedRevision === null ||
            Number.isSafeInteger(t.approvedRevision)) &&
          typeof t.feedback === "string" &&
          t.feedback.length <= 4000 &&
          Array.isArray(t.messages) &&
          t.messages.length <= 500 &&
          t.messages.every((m) => m && clean(m.author) && clean(m.text)),
      )
    )
      return null;
    if (
      !normalized.every((t) =>
        t.phase === "discovery" || t.phase === "building"
          ? t.revision === 0 && t.approvedRevision === null
          : t.revision > 0 &&
            (t.phase === "review" || t.phase === "released"
              ? t.approvedRevision === t.revision
              : t.approvedRevision === null),
      )
    )
      return null;
    if (new Set(data.threads.map((t) => t.id)).size !== data.threads.length)
      return null;
    const restored = normalized.map((t) =>
      data.version !== 3 ||
      (t.records?.migrated === true && !t.records.observed)
        ? migrateRecords(t)
        : t,
    );
    if (!restored.every((t) => validRecords(t) && validJobs(t) && (t.lifecycle === undefined || validateLifecycle(t.lifecycle)))) return null;
    if (!validThreadHierarchy(restored)) return null;
    return restored.map(normalizeThreadHierarchy).map(withPrimaryBrief).map(describe);
  } catch {
    return null;
  }
}

function validMembers(members) {
  return (
    Array.isArray(members) &&
    members.length > 0 &&
    members.length <= 20 &&
    members.every(
      (m) =>
        m &&
        clean(m.id) &&
        clean(m.name) &&
        m.name.length <= 80 &&
        ["owner", "member", "reviewer"].includes(m.role),
    ) &&
    members.filter((m) => m.role === "owner").length === 1 &&
    members.some((m) => m.id === "owner" && m.role === "owner") &&
    new Set(members.map((m) => m.id)).size === members.length
  );
}
export function addMember(thread, name, role = "member") {
  if (
    !clean(name) ||
    name.trim().length > 80 ||
    !["member", "reviewer"].includes(role)
  )
    throw new Error("Enter a name of up to 80 characters.");
  if (thread.members.length >= 20)
    throw new Error("This demo supports up to 20 people per thread.");
  if (thread.messages.length >= 500)
    throw new Error("This thread has reached its conversation limit.");
  if (
    thread.members.some(
      (m) => m.name.toLowerCase() === name.trim().toLowerCase(),
    )
  )
    throw new Error("This person is already in the thread.");
  const member = {
    id: `member-${thread.members.length + 1}`,
    name: name.trim(),
    role,
  };
  const updated = describe({
    ...thread,
    members: [...thread.members, member],
    messages: [
      ...thread.messages,
      {
        author: "System · demo",
        text: `${member.name} joined the demo thread${role === "reviewer" ? " as a release reviewer" : ""}. No invitation was sent.`,
      },
    ],
  });
  return updated;
}
