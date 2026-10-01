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
export function createThread(idea, scope, id) {
  if (!clean(idea) || !["Individual", "Team"].includes(scope) || !clean(id))
    throw new Error("Add an idea and choose a workspace.");
  return describe({
    id,
    title: idea.trim().slice(0, 85),
    brief: idea.trim(),
    scope,
    phase: "discovery",
    revision: 0,
    approvedRevision: null,
    feedback: "",
    messages: [
      { author: "You", text: idea.trim() },
      {
        author: "Discovery · demo",
        text: "Let’s make this concrete. Who is this for, and what is the smallest useful outcome? Refine the brief here, then agree to build a first prototype.",
      },
    ],
  });
}
function describe(t) {
  return {
    ...t,
    project: t.scope === "Team" ? "Team workspace" : "Personal",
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
  if (!["owner", "reviewer"].includes(actor))
    throw new Error("Choose a demo participant.");
  if (thread.messages.length > 496)
    throw new Error(
      "This demo thread has reached its conversation limit. Start another thread.",
    );
  const author = actor === "owner" ? "You" : "Sam · reviewer";
  const add = (t, text) =>
    describe({
      ...t,
      messages: [...t.messages, { author: "System · demo", text }],
    });
  if (action === "message") {
    if (
      !clean(value) ||
      !["discovery", "prototype", "review"].includes(thread.phase)
    )
      throw new Error(
        "Feedback is available during discovery and prototype review.",
      );
    const t = {
      ...thread,
      messages: [...thread.messages, { author, text: value.trim() }],
    };
    if (t.phase === "discovery") {
      const brief = `${t.brief}\n${value.trim()}`;
      if (brief.length > 4000)
        throw new Error(
          "The brief has reached its 4,000-character limit. Shorten this message before sending.",
        );
      return add(
        { ...t, brief },
        "Added to the brief. Review the shared outcome on the right; when it’s ready, agree to build.",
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
      "Feedback saved on a new demo revision. The sample preview records your request; a connected delivery worker would implement it. Review this revision before releasing.",
    );
  }
  if (action === "build" && thread.phase === "discovery" && actor === "owner")
    return add(
      { ...thread, phase: "building" },
      "Brief agreed. Delivery would now work asynchronously from this scope. For this concept, open the sample prototype to continue.",
    );
  if (action === "complete" && thread.phase === "building")
    return add(
      { ...thread, phase: "prototype", revision: 1 },
      "Sample prototype ready. Try adding and completing ideas, then leave feedback or review the release.",
    );
  if (action === "review" && thread.phase === "prototype")
    return add(
      { ...thread, phase: "review", approvedRevision: thread.revision },
      `Revision ${thread.revision} is ready for release review.${thread.scope === "Team" ? " Sam must approve this team release." : ""}`,
    );
  if (
    action === "release" &&
    thread.phase === "review" &&
    thread.approvedRevision === thread.revision &&
    (thread.scope === "Individual" ? actor === "owner" : actor === "reviewer")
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
  const raw = JSON.stringify({ version: 1, threads });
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
      data.version !== 1 ||
      !Array.isArray(data.threads) ||
      !data.threads.length ||
      data.threads.length > 100
    )
      return null;
    if (
      !data.threads.every(
        (t) =>
          t &&
          clean(t.id) &&
          clean(t.title) &&
          clean(t.brief) &&
          ["Team", "Individual"].includes(t.scope) &&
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
      !data.threads.every((t) =>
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
    return data.threads.map(describe);
  } catch {
    return null;
  }
}
