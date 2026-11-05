// What the Sandbox snapshot settings page says about one runtime's snapshot.
// The API returns the current ready snapshot and the latest build separately; this
// reads them into one state a member can act on. Nothing here guesses: "behind"
// is shown only when there is a snapshot and the latest build was started because
// the thread image changed.

export const RUNTIMES = ["standard", "docker"];
export const RUNTIME_LABEL = { standard: "Standard", docker: "Docker" };
export const POLL_MS = 5000;
/** While nothing is building: a merge or a new thread image queues a build that this page did not start. */
export const IDLE_POLL_MS = 30000;

/** First seven characters of a commit. */
export const shortCommit = (commit) => (typeof commit === "string" ? commit.slice(0, 7) : "");

/** `sha256:` and the first twelve hex digits of a pinned image reference or image ID. */
export function shortDigest(reference) {
  const hex = typeof reference === "string" ? reference.match(/sha256:([0-9a-f]{64})$/)?.[1] : undefined;
  return hex ? `sha256:${hex.slice(0, 12)}` : "";
}

const UNITS = [["day", 86400], ["hour", 3600], ["minute", 60]];
/** "3 hours ago", "just now"; empty when the time is missing or unreadable. */
export function relativeTime(iso, now = Date.now()) {
  const then = Date.parse(iso ?? "");
  if (Number.isNaN(then)) return "";
  const seconds = Math.round((now - then) / 1000);
  if (seconds < 45) return "just now";
  const formatter = new Intl.RelativeTimeFormat("en", { numeric: "auto" });
  for (const [unit, size] of UNITS) if (seconds >= size) return formatter.format(-Math.floor(seconds / size), unit);
  return formatter.format(-1, "minute");
}

/** When the state's build began waiting (requested) or running (building); undefined otherwise. */
export function pendingSince(state) {
  if (state?.kind === "requested") return state.build?.requestedAt ?? undefined;
  if (state?.kind === "building") return state.build?.startedAt ?? undefined;
  return undefined;
}

export const TRIGGER_LABEL = {
  manual: "Rebuild requested by a member",
  source: "Recipe or its files changed",
  base: "New thread image",
};

/**
 * @param {object | undefined} record one entry of the snapshots response, or nothing
 * @returns {{kind: "none"|"ready"|"building"|"requested"|"behind"|"failed", pending: boolean, current: object | null, build: object | null}}
 *   `behind` is a build in progress, or one that failed, for a new thread image of a
 *   record with a snapshot: that snapshot is no longer served, so threads use the plain
 *   thread image. Without a snapshot, such a build is a first build like any other.
 */
export function describeSnapshot(record) {
  const build = record?.build ?? null;
  const current = record?.current ?? null;
  const status = build?.status;
  if (!record || (!current && !status)) return { kind: "none", pending: false, current: null, build: null };
  const pending = status === "requested" || status === "building";
  const forNewThreadImage = Boolean(current) && build?.trigger === "base" && (pending || status === "failed");
  if (forNewThreadImage) return { kind: "behind", pending, current, build };
  if (pending) return { kind: status, pending, current, build };
  if (status === "failed") return { kind: "failed", pending, current, build };
  return { kind: current ? "ready" : "none", pending, current, build };
}

const sameSource = (a, b) => a?.commit === b?.commit && a?.recipe === b?.recipe && (a?.recipeSha256 ?? null) === (b?.recipeSha256 ?? null);
const contribution = (source) => (source ? { commit: source.commit, recipe: source.recipe === true, recipeSha256: source.recipeSha256 ?? null } : null);

/**
 * One row per repository the snapshot uses, in link order: what the current snapshot
 * took from it and, when the latest build is not the current snapshot (queued, running
 * or failed) and recorded its sources, what that build took.
 * @returns {{repositoryId: string, fullName: string, provider: string, current: object | null, latest: object | null, changed: boolean, dropped: boolean}[]}
 *   `dropped`: the latest build no longer used this repository (it was unlinked).
 */
export function describeSources(state) {
  const current = state?.current?.sources ?? [];
  const status = state?.build?.status;
  const latest = status && status !== "ready" ? state.build.sources ?? [] : [];
  const order = [...latest, ...current.filter((source) => !latest.some((other) => other.repositoryId === source.repositoryId))];
  return order.map((source) => {
    const now = current.find((other) => other.repositoryId === source.repositoryId);
    const next = latest.find((other) => other.repositoryId === source.repositoryId);
    return {
      repositoryId: source.repositoryId, fullName: source.fullName, provider: source.provider,
      current: contribution(now), latest: contribution(next), changed: Boolean(next) && !sameSource(now, next),
      dropped: latest.length > 0 && !next,
    };
  });
}

export const PROVIDER_LABEL = { github: "GitHub", our_git: "Our Git" };

/**
 * The runtimes to show: those the installation reports, in a fixed order. Before it
 * reports them, the runtimes that have a record, or docker, which every installation has.
 */
export function shownRuntimes(records, reported) {
  if (Array.isArray(reported) && reported.length > 0) return RUNTIMES.filter((runtime) => reported.includes(runtime));
  const recorded = RUNTIMES.filter((runtime) => (records ?? []).some((record) => record.runtime === runtime));
  return recorded.length > 0 ? recorded : ["docker"];
}

/** Where a runtime's threads run, given the runtimes shown. */
export function runtimeDescription(runtime, shown) {
  if (runtime === "standard") return "Where threads start.";
  return shown.includes("standard") ? "Used once a thread is promoted to Docker." : "Where threads run on this installation.";
}

/** Rebuild is offered to members who may approve, and not while a build is queued or running. */
export const canRebuild = (permitted, state) => permitted === true && !state.pending;

/**
 * Milliseconds until the next refresh: fast while something changes, slow otherwise, null while nobody is looking.
 * A running recipe thread counts: its merge queues the build this page should show.
 */
export function nextPollDelay(records, visible = true, repositories = []) {
  if (!visible) return null;
  const building = (records ?? []).some((record) => describeSnapshot(record).pending);
  return building || (repositories ?? []).some((repository) => threadActive(repository.thread)) ? POLL_MS : IDLE_POLL_MS;
}

/** The records with `runtime` shown as queued, until the server's answer replaces it. */
export function withRequested(records, runtime, projectId, memberId, now = new Date()) {
  const build = { status: "requested", trigger: "manual", requestedBy: memberId, requestedAt: now.toISOString(), fingerprint: null, sourceCommit: null, startedAt: null, finishedAt: null, logTail: null, sources: null };
  const found = records.some((record) => record.runtime === runtime);
  const next = records.map((record) => (record.runtime === runtime ? { ...record, build: { ...record.build, ...build } } : record));
  return found ? next : [...next, { projectId, runtime, current: null, build, updatedAt: build.requestedAt }];
}

// ponytail: matched by prefix. The owner (apps/agent snapshot_builder.rs) and Studio's
// claim (project_snapshots.rs, snapshot_trials.rs) start these logs this way; a
// structured failure kind needs a column, add one if more kinds appear.
const BUILDER_PROBLEMS = [
  "The snapshot build could not run",
  "Could not read this project's repositories",
  "No sandbox runtime on this installation",
];
/** The owner's session deadline: usually a slow recipe, so a retry alone would end the same way. */
const OUT_OF_TIME = "the snapshot build ran out of time";
/** Whether a failed build's log says the builder failed, not the recipe. */
export const builderProblem = (log) => typeof log === "string" && !log.includes(OUT_OF_TIME)
  && BUILDER_PROBLEMS.some((prefix) => log.startsWith(prefix));

/** Recipe thread states that mean the thread is still working. */
const ACTIVE_THREAD = new Set(["queued", "running", "waiting"]);
export const threadActive = (thread) => ACTIVE_THREAD.has(thread?.state);

/** A plain message for a failed rebuild request. */
export function rebuildMessage(error) {
  // A 409 is a running build, or a runtime this installation does not have (Studio says which).
  if (error?.status === 409) return error.message && !/already running/.test(error.message)
    ? error.message
    : "A snapshot build is already running for this project. Its result will appear here.";
  if (error?.status === 403) return "You don't have permission to rebuild this project's snapshot.";
  if (error?.status === 404) return "This project is no longer available.";
  return error?.message || "Could not request a rebuild. Try again.";
}
