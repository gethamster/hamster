// What the Sandbox snapshot settings page says about one runtime's snapshot.
// The API returns the current ready snapshot and the latest build separately; this
// reads them into one state a member can act on. Nothing here guesses: "behind"
// is shown only when the latest build was started because the thread image changed.

export const RUNTIMES = ["standard", "docker"];
export const RUNTIME_LABEL = { standard: "Standard", docker: "Docker" };
export const POLL_MS = 5000;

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

export const TRIGGER_LABEL = {
  manual: "Rebuild requested by a member",
  source: "Recipe or its files changed",
  base: "New thread image",
};

/**
 * @param {object | undefined} record one entry of the snapshots response, or nothing
 * @returns {{kind: "none"|"ready"|"building"|"requested"|"behind"|"failed", pending: boolean, current: object | null, build: object | null}}
 *   `behind` is a build in progress, or one that failed, for a new thread image: such a
 *   record's snapshot is no longer served, so threads use the plain thread image.
 */
export function describeSnapshot(record) {
  const build = record?.build ?? null;
  const current = record?.current ?? null;
  const status = build?.status;
  if (!record || (!current && !status)) return { kind: "none", pending: false, current: null, build: null };
  const pending = status === "requested" || status === "building";
  const forNewThreadImage = build?.trigger === "base" && (pending || status === "failed");
  if (forNewThreadImage) return { kind: "behind", pending, current, build };
  if (pending) return { kind: status, pending, current, build };
  if (status === "failed") return { kind: "failed", pending, current, build };
  return { kind: current ? "ready" : "none", pending, current, build };
}

/** Rebuild is offered to members who may approve, and not while a build is queued or running. */
export const canRebuild = (permitted, state) => permitted === true && !state.pending;

/** Milliseconds until the next refresh, or null when nothing is changing or nobody is looking. */
export function nextPollDelay(records, visible = true) {
  if (!visible) return null;
  return (records ?? []).some((record) => describeSnapshot(record).pending) ? POLL_MS : null;
}

/** The records with `runtime` shown as queued, until the server's answer replaces it. */
export function withRequested(records, runtime, projectId, memberId, now = new Date()) {
  const build = { status: "requested", trigger: "manual", requestedBy: memberId, requestedAt: now.toISOString(), fingerprint: null, sourceCommit: null, startedAt: null, finishedAt: null, logTail: null };
  const found = records.some((record) => record.runtime === runtime);
  const next = records.map((record) => (record.runtime === runtime ? { ...record, build: { ...record.build, ...build } } : record));
  return found ? next : [...next, { projectId, runtime, current: null, build, updatedAt: build.requestedAt }];
}

/** A plain message for a failed rebuild request. */
export function rebuildMessage(error) {
  if (error?.status === 409) return "A snapshot build is already running for this project. Its result will appear here.";
  if (error?.status === 403) return "You don't have permission to rebuild this project's snapshot.";
  if (error?.status === 404) return "This project is no longer available.";
  return error?.message || "Could not request a rebuild. Try again.";
}
