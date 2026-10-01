import test from "node:test";
import assert from "node:assert/strict";
import { createThread, transition, decode, encode } from "./workflow.mjs";
const make = () =>
  createThread("A simple place to collect ideas", "Team", "demo");
test("build requires agreement and reviewer cannot start it", () => {
  const thread = make();
  assert.throws(() => transition(thread, "complete", "owner"));
  assert.throws(() => transition(thread, "build", "reviewer"));
  const next = transition(thread, "build", "owner");
  assert.equal(next.phase, "building");
  assert.equal(thread.phase, "discovery");
});
test("feedback invalidates release review and increments prototype revision", () => {
  let t = transition(transition(make(), "build", "owner"), "complete", "owner");
  t = transition(t, "review", "owner");
  const revision = t.revision;
  t = transition(t, "message", "reviewer", "Make the title shorter");
  assert.equal(t.phase, "prototype");
  assert.equal(t.revision, revision + 1);
  assert.equal(t.approvedRevision, null);
  assert.throws(() => transition(t, "release", "reviewer"));
});
test("team release needs reviewer and exact revision", () => {
  let t = transition(
    transition(transition(make(), "build", "owner"), "complete", "owner"),
    "review",
    "owner",
  );
  assert.throws(() => transition(t, "release", "owner"));
  assert.throws(() =>
    transition({ ...t, approvedRevision: 0 }, "release", "reviewer"),
  );
  assert.equal(transition(t, "release", "reviewer").phase, "released");
});
test("individual owner can release and conversations round trip", () => {
  let t = createThread("My idea", "Individual", "personal");
  t = transition(t, "message", "owner", "Keep it small");
  assert.equal(t.messages.at(-2).text, "Keep it small");
  for (const action of ["build", "complete", "review", "release"])
    t = transition(t, action, "owner");
  assert.deepEqual(decode(encode([t])), [t]);
});
test("persistence rejects malformed and oversized state", () => {
  for (const raw of [
    "oops",
    "{}",
    "[]",
    JSON.stringify({ version: 1, threads: [{ id: "x" }] }),
  ])
    assert.equal(decode(raw), null);
  assert.equal(decode("x".repeat(2000001)), null);
});
test("persistence rejects invalid nested messages and impossible release snapshots", () => {
  const t = make();
  for (const bad of [
    { ...t, messages: [null] },
    { ...t, messages: [{ author: "You", text: {} }] },
    { ...t, phase: "released", revision: 2, approvedRevision: 1 },
    { ...t, phase: "unknown" },
    { ...t, revision: -1 },
  ])
    assert.equal(decode(JSON.stringify({ version: 1, threads: [bad] })), null);
  assert.equal(decode(JSON.stringify({ version: 1, threads: [t, t] })), null);
});
test("empty input and unavailable phase cannot change conversation", () => {
  const t = make();
  assert.throws(() => createThread("  ", "Team", "x"));
  assert.throws(() => transition(t, "message", "owner", " "));
  const building = transition(t, "build", "owner");
  assert.throws(() => transition(building, "message", "owner", "change"));
  assert.equal(t.messages.length, 2);
});
test("brief overflow rejects refinement without losing the original goal", () => {
  const t = createThread(
    "Original goal: " + "a".repeat(3980),
    "Individual",
    "limit",
  );
  const before = structuredClone(t);
  assert.throws(
    () =>
      transition(
        t,
        "message",
        "owner",
        "A new request that exceeds the brief limit",
      ),
    /brief.*limit/i,
  );
  assert.deepEqual(t, before);
});
test("encoding rejects snapshots the loader cannot accept", () => {
  assert.throws(
    () =>
      encode(
        Array.from({ length: 101 }, (_, i) =>
          createThread("Idea", "Individual", `t${i}`),
        ),
      ),
    /limit|save/i,
  );
  const large = Array.from({ length: 10 }, (_, i) => ({
    ...createThread("Idea", "Individual", `t${i}`),
    messages: Array.from({ length: 100 }, () => ({
      author: "You",
      text: "a".repeat(3000),
    })),
  }));
  assert.throws(() => encode(large), /limit|save/i);
});
