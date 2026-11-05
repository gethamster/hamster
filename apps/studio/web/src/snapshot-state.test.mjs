import test from "node:test";
import assert from "node:assert/strict";
import { canRebuild, describeSnapshot, nextPollDelay, rebuildMessage, relativeTime, shortCommit, shortDigest, withRequested, POLL_MS } from "./snapshot-state.mjs";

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
test("rebuild needs permission and no build in flight", () => {
  assert.equal(canRebuild(true, describeSnapshot(record("ready"))), true);
  assert.equal(canRebuild(true, describeSnapshot(record("failed"))), true);
  assert.equal(canRebuild(true, describeSnapshot(undefined)), true);
  assert.equal(canRebuild(false, describeSnapshot(record("ready"))), false);
  assert.equal(canRebuild(undefined, describeSnapshot(record("ready"))), false);
  assert.equal(canRebuild(true, describeSnapshot(record("requested", "manual"))), false);
  assert.equal(canRebuild(true, describeSnapshot(record("building"))), false);
});
test("polling runs only while a build is in flight and the page is visible", () => {
  assert.equal(nextPollDelay([record("building")]), POLL_MS);
  assert.equal(nextPollDelay([record("ready"), record("requested", "manual")]), POLL_MS);
  assert.equal(nextPollDelay([record("ready"), record("failed")]), null);
  assert.equal(nextPollDelay([record("building")], false), null);
  assert.equal(nextPollDelay(null), null);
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
