import test from "node:test";
import assert from "node:assert/strict";
import { builderProblem, pendingSince, canRebuild, describeSnapshot, describeSources, nextPollDelay, rebuildMessage, relativeTime, runtimeDescription, shortCommit, shortDigest, shownRuntimes, withRequested, POLL_MS, IDLE_POLL_MS } from "./snapshot-state.mjs";

const digest = "ab".repeat(32);
const current = { image: `registry/snapshots@sha256:${digest}`, baseImage: `registry/thread@sha256:${"cd".repeat(32)}`, fingerprint: "f", sourceCommit: "995be55".padEnd(40, "0"), readyAt: "2026-11-05T00:00:00Z" };
const record = (status, trigger = "source", cur = current) => ({ projectId: "p", runtime: "standard", current: cur, build: { status, trigger } });

test("no record, or a record with neither snapshot nor build, is none", () => {
  assert.equal(describeSnapshot(undefined).kind, "none");
  assert.equal(describeSnapshot({ runtime: "standard", current: null, build: { status: null } }).kind, "none");
});
test("each build status maps to a state", () => {
  assert.equal(describeSnapshot(record("ready")).kind, "ready");
  assert.equal(describeSnapshot(record("building")).kind, "building");
  assert.equal(describeSnapshot(record("requested", "manual")).kind, "requested");
  assert.equal(describeSnapshot(record("failed")).kind, "failed");
  assert.equal(describeSnapshot(record("failed", "manual", null)).kind, "failed");
});
test("a build for a new thread image is behind, whether running or failed", () => {
  assert.equal(describeSnapshot(record("building", "base")).kind, "behind");
  assert.equal(describeSnapshot(record("requested", "base")).kind, "behind");
  assert.equal(describeSnapshot(record("failed", "base")).kind, "behind");
  assert.equal(describeSnapshot(record("ready", "base")).kind, "ready");
});
test("a first build is never behind, whatever started it", () => {
  assert.equal(describeSnapshot(record("requested", "base", null)).kind, "requested");
  assert.equal(describeSnapshot(record("building", "base", null)).kind, "building");
  assert.equal(describeSnapshot(record("failed", "base", null)).kind, "failed");
});
test("only the runtimes the installation reports are shown", () => {
  const docker = { ...record("ready"), runtime: "docker" };
  assert.deepEqual(shownRuntimes([record("ready")], ["docker"]), ["docker"]);
  assert.deepEqual(shownRuntimes([], ["docker", "standard"]), ["standard", "docker"]);
  assert.deepEqual(shownRuntimes([docker, record("ready")], null), ["standard", "docker"], "unknown: what records exist");
  assert.deepEqual(shownRuntimes([], undefined), ["docker"], "unknown and nothing recorded: docker");
  assert.match(runtimeDescription("docker", ["docker"]), /Where threads run/);
  assert.match(runtimeDescription("docker", ["standard", "docker"]), /promoted to Docker/);
});
test("rebuild needs permission and no build in flight", () => {
  assert.equal(canRebuild(true, describeSnapshot(record("ready"))), true);
  assert.equal(canRebuild(true, describeSnapshot(record("failed"))), true);
  assert.equal(canRebuild(true, describeSnapshot(undefined)), true);
  assert.equal(canRebuild(false, describeSnapshot(record("ready"))), false);
  assert.equal(canRebuild(undefined, describeSnapshot(record("ready"))), false);
  assert.equal(canRebuild(true, describeSnapshot(record("requested", "manual"))), false);
  assert.equal(canRebuild(true, describeSnapshot(record("building"))), false);
});
test("polling is fast while a build is in flight, slow otherwise, and off while the page is hidden", () => {
  assert.equal(nextPollDelay([record("building")]), POLL_MS);
  assert.equal(nextPollDelay([record("ready"), record("requested", "manual")]), POLL_MS);
  assert.equal(nextPollDelay([record("ready"), record("failed")]), IDLE_POLL_MS);
  assert.equal(nextPollDelay([record("building")], false), null);
  assert.equal(nextPollDelay(null), IDLE_POLL_MS);
});
test("an optimistic request replaces or adds the runtime's build", () => {
  const next = withRequested([record("failed")], "standard", "p", "me", new Date("2026-11-05T01:00:00Z"));
  assert.equal(next[0].build.status, "requested");
  assert.equal(next[0].build.logTail, null);
  assert.equal(next[0].current, current);
  const added = withRequested([], "docker", "p", "me");
  assert.equal(added[0].runtime, "docker");
  assert.equal(added[0].current, null);
  assert.equal(describeSnapshot(added[0]).kind, "requested");
});
test("rebuild failures read plainly", () => {
  assert.match(rebuildMessage({ status: 409 }), /already running/);
  assert.match(rebuildMessage({ status: 409, message: "A snapshot build is already running for this project." }), /Its result will appear here/);
  assert.equal(rebuildMessage({ status: 409, message: "This installation has no standard runtime, so it cannot build a snapshot for it." }),
    "This installation has no standard runtime, so it cannot build a snapshot for it.");
  assert.match(rebuildMessage({ status: 403 }), /permission/);
  assert.equal(rebuildMessage({ status: 500, message: "Studio can't reach the server right now." }), "Studio can't reach the server right now.");
  assert.match(rebuildMessage(undefined), /Try again/);
});
test("short forms", () => {
  assert.equal(shortCommit("995be55".padEnd(40, "0")), "995be55");
  assert.equal(shortDigest(current.image), `sha256:${digest.slice(0, 12)}`);
  assert.equal(shortDigest(`sha256:${digest}`), `sha256:${digest.slice(0, 12)}`);
  assert.equal(shortDigest("latest"), "");
  const now = Date.parse("2026-11-05T12:00:00Z");
  assert.equal(relativeTime("2026-11-05T11:59:50Z", now), "just now");
  assert.equal(relativeTime("2026-11-05T09:00:00Z", now), "3 hours ago");
  assert.equal(relativeTime("2026-11-03T12:00:00Z", now), "2 days ago");
  assert.equal(relativeTime("garbage", now), "");
});
test("sources list each repository's contribution, current and latest build", () => {
  const src = (id, c, recipe = true) => ({ repositoryId: id, fullName: `acme/${id}`, provider: "github", commit: c.repeat(40), recipe, recipeSha256: recipe ? c.repeat(64) : null });
  const withSources = (status, now, next) => ({ projectId: "p", runtime: "standard", current: { ...current, sources: now }, build: { status, trigger: "source", sources: next } });
  assert.deepEqual(describeSources(describeSnapshot(undefined)), []);
  const ready = describeSources(describeSnapshot(withSources("ready", [src("api", "a"), src("web", "b", false)], [src("api", "a"), src("web", "b", false)])));
  assert.deepEqual(ready.map(r => [r.fullName, r.current.recipe, r.latest, r.changed, r.dropped]), [["acme/api", true, null, false, false], ["acme/web", false, null, false, false]]);
  const failed = describeSources(describeSnapshot(withSources("failed", [src("api", "a"), src("old", "c")], [src("new", "d"), src("api", "e")])));
  assert.deepEqual(failed.map(r => [r.repositoryId, Boolean(r.current), Boolean(r.latest), r.changed, r.dropped]),
    [["new", false, true, true, false], ["api", true, true, true, false], ["old", true, false, false, true]]);
  const queued = describeSources(describeSnapshot(withSources("requested", [src("api", "a")], null)));
  assert.deepEqual(queued.map(r => [r.repositoryId, r.latest, r.dropped]), [["api", null, false]]);
  const optimistic = withRequested([withSources("failed", [src("api", "a")], [src("api", "e")])], "standard", "p", "me");
  assert.equal(optimistic[0].build.sources, null);
});

test("a building state counts from its start, a requested one from its request", () => {
  const times = { requestedAt: "2026-11-05T01:00:00Z", startedAt: "2026-11-05T02:00:00Z" };
  const state = status => describeSnapshot({ ...record(status), build: { status, trigger: "manual", ...times } });
  assert.equal(pendingSince(state("building")), times.startedAt);
  assert.equal(pendingSince(state("requested")), times.requestedAt);
  assert.equal(pendingSince(state("ready")), undefined);
});

test("builder failures are told apart from recipe failures, and a working recipe thread keeps polling", () => {
  assert.equal(builderProblem("The snapshot build could not run: OpenShell exec stream returned Internal error"), true);
  assert.equal(builderProblem("Could not read this project's repositories: GitHub is unavailable. Try again. Check Settings → Source, then rebuild."), true);
  assert.equal(builderProblem("The image build failed (exit 10).\n#5 ERROR: npm ci"), false);
  assert.equal(builderProblem(null), false);
  // The 45-minute limit usually means a slow recipe: a retry would end the same way.
  assert.equal(builderProblem("The snapshot build could not run: the snapshot build ran out of time"), false);
  assert.equal(nextPollDelay([], true, [{ thread: { state: "running" } }]), POLL_MS);
  assert.equal(nextPollDelay([], true, [{ thread: { state: "ready" } }]), IDLE_POLL_MS);
  assert.equal(nextPollDelay([], false, [{ thread: { state: "running" } }]), null);
});
