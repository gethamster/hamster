import test from "node:test";
import assert from "node:assert/strict";
import { createThread, transition, encode, decode } from "./workflow.mjs";
const run = (t, ...steps) =>
  steps.reduce((t, s) => transition(t, s, "owner"), t);
test("snapshots carry brief through preview, approval and immutable release", () => {
  const t = run(
    createThread("Collect ideas", "lineage"),
    "build",
    "complete",
    "review",
    "release",
  );
  assert.equal(t.records.releases[0].revision, 1);
  assert.equal(t.records.approvals[0].status, "approved");
  assert.ok(
    t.records.releases[0].artifactIds.includes(t.records.artifacts[0].id),
  );
  assert.equal(t.records.prototypes[0].brief, "Collect ideas");
  assert.deepEqual(decode(encode([t])), [t]);
});
test("feedback preserves old snapshot and supersedes only pending approval", () => {
  const old = run(
    createThread("Ideas", "history"),
    "build",
    "complete",
    "review",
  );
  const next = transition(old, "message", "owner", "Make it simpler");
  assert.equal(next.records.prototypes.length, 2);
  assert.deepEqual(next.records.prototypes[0], old.records.prototypes[0]);
  assert.equal(next.records.approvals[0].status, "superseded");
  assert.throws(() => transition(next, "release", "owner"));
});
test("legacy migration preserves conversation and identifies reconstructed history", () => {
  const { records: _records, ...legacy } = run(
    createThread("Existing work", "old"),
    "build",
    "complete",
  );
  const migrated = decode(JSON.stringify({ version: 2, threads: [legacy] }))[0];
  assert.deepEqual(migrated.messages, legacy.messages);
  assert.equal(migrated.records.migrated, true);
  assert.equal(migrated.records.prototypes[0].revision, 1);
});
test("version three rejects malformed lineage", () => {
  const t = run(
    createThread("Ideas", "validation"),
    "build",
    "complete",
    "review",
    "release",
  );
  const bad = {
    ...t,
    records: {
      ...t.records,
      releases: [{ ...t.records.releases[0], artifactIds: ["missing"] }],
    },
  };
  assert.equal(decode(JSON.stringify({ version: 3, threads: [bad] })), null);
});

test("additive examples preserve existing threads and contain complete revision histories", async () => {
  const { addDemoThreads } = await import("./demo.mjs");
  const existing = createThread("My private draft", "my-thread");
  const first = addDemoThreads([existing]);
  assert.equal(
    first.find((t) => t.id === "my-thread"),
    existing,
  );
  assert.deepEqual(addDemoThreads(first), first);
  const released = first.find((t) => t.id === "DEMO-ESTIMATE");
  assert.equal(released.records.prototypes.length, 2);
  assert.deepEqual(
    released.records.approvals.map((a) => a.status),
    ["superseded", "approved"],
  );
  assert.equal(released.records.releases[0].revision, 2);
  assert.deepEqual(decode(encode(first)), first);
});
test("storage rejects stale pending approvals and nonexistent current prototypes", () => {
  const t = run(createThread("Ideas", "stale"), "build", "complete", "review");
  const next = transition(t, "message", "owner", "Refine the view");
  const stale = {
    ...next,
    records: { ...next.records, approvals: t.records.approvals },
  };
  assert.equal(decode(JSON.stringify({ version: 3, threads: [stale] })), null);
  const missing = { ...next, records: { ...next.records, prototypes: [] } };
  assert.equal(
    decode(JSON.stringify({ version: 3, threads: [missing] })),
    null,
  );
});

test("legacy release does not fabricate approval identity, release time, or events", () => {
  const { records: _records, ...old } = run(
    createThread("Legacy released work", "legacy-release"),
    "build",
    "complete",
    "review",
    "release",
  );
  const migrated = decode(JSON.stringify({ version: 2, threads: [old] }))[0];
  assert.equal(migrated.phase, "released");
  assert.deepEqual(migrated.records.approvals, []);
  assert.deepEqual(migrated.records.releases, []);
  assert.deepEqual(migrated.records.events, []);
  assert.deepEqual(migrated.records.observed, {
    phase: "released",
    revision: 1,
  });
  assert.deepEqual(decode(encode([migrated])), [migrated]);
});
test("contradictory snapshots, release lineage, and approver identities are rejected", () => {
  const t = run(
    createThread("Agreed work", "integrity"),
    "build",
    "complete",
    "review",
    "release",
  );
  const invalid = (records) =>
    assert.equal(
      decode(JSON.stringify({ version: 3, threads: [{ ...t, records }] })),
      null,
    );
  for (const patch of [
    { brief: "Unagreed work" },
    { previewKind: "notes" },
    { feedback: "Unrecorded feedback" },
  ])
    invalid({
      ...t.records,
      prototypes: [{ ...t.records.prototypes[0], ...patch }],
    });
  invalid({
    ...t.records,
    releases: [{ ...t.records.releases[0], artifactIds: [] }],
  });
  invalid({
    ...t.records,
    approvals: [{ ...t.records.approvals[0], artifactIds: [] }],
  });
  invalid({
    ...t.records,
    approvals: [{ ...t.records.approvals[0], approvedBy: "invented" }],
  });
});

test("a legacy pending review needs a new explicit request before release", () => {
  const { records: _records, ...old } = run(
    createThread("Legacy review", "legacy-review"),
    "build",
    "complete",
    "review",
  );
  let t = decode(JSON.stringify({ version: 2, threads: [old] }))[0];
  assert.deepEqual(t.records.approvals, []);
  assert.throws(() => transition(t, "release", "owner"));
  t = transition(t, "review", "owner");
  t = transition(t, "release", "owner");
  assert.equal(t.records.approvals[0].approvedBy, "owner");
  assert.deepEqual(decode(encode([t])), [t]);
});
