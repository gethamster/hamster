import test from "node:test";
import assert from "node:assert/strict";
import {
  createThread,
  addMember,
  transition,
  decode,
  encode,
} from "./workflow.mjs";
const make = () =>
  addMember(
    createThread("A simple place to collect ideas", "demo"),
    "Sam",
    "reviewer",
  );
test("build requires agreement and reviewer cannot start it", () => {
  const thread = make();
  assert.throws(() => transition(thread, "complete", "owner"));
  assert.throws(() => transition(thread, "build", "member-2"));
  const next = transition(thread, "build", "owner");
  assert.equal(next.phase, "building");
  assert.equal(thread.phase, "discovery");
});
test("feedback invalidates release review and increments prototype revision", () => {
  let t = transition(transition(make(), "build", "owner"), "complete", "owner");
  t = transition(t, "review", "owner");
  const revision = t.revision;
  t = transition(t, "message", "member-2", "Make the title shorter");
  assert.equal(t.phase, "prototype");
  assert.equal(t.revision, revision + 1);
  assert.equal(t.approvedRevision, null);
  assert.throws(() => transition(t, "release", "member-2"));
});
test("team release needs reviewer and exact revision", () => {
  let t = transition(
    transition(transition(make(), "build", "owner"), "complete", "owner"),
    "review",
    "owner",
  );
  assert.throws(() => transition(t, "release", "owner"));
  assert.throws(() =>
    transition({ ...t, approvedRevision: 0 }, "release", "member-2"),
  );
  assert.equal(transition(t, "release", "member-2").phase, "released");
});
test("individual owner can release and conversations round trip", () => {
  let t = createThread("My idea", "personal");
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
test("empty input cannot change conversation", () => {
  const t = make();
  assert.throws(() => createThread("  ", "x"));
  assert.throws(() => transition(t, "message", "owner", " "));
  const building = transition(t, "build", "owner");
  const discussed = transition(building, "message", "owner", "change");
  assert.equal(discussed.phase, "building");
  assert.equal(discussed.revision, building.revision);
  assert.deepEqual(discussed.records.artifacts, building.records.artifacts);
  assert.deepEqual(discussed.records.prototypes, building.records.prototypes);
  assert.equal(discussed.messages.at(-1).text, "change");
  assert.equal(t.messages.length, 3);
});
test("brief overflow rejects refinement without losing the original goal", () => {
  const t = createThread("Original goal: " + "a".repeat(3980), "limit");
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
        Array.from({ length: 101 }, (_, i) => createThread("Idea", `t${i}`)),
      ),
    /limit|save/i,
  );
  const large = Array.from({ length: 10 }, (_, i) => ({
    ...createThread("Idea", `t${i}`),
    messages: Array.from({ length: 100 }, () => ({
      author: "You",
      text: "a".repeat(3000),
    })),
  }));
  assert.throws(() => encode(large), /limit|save/i);
});

test("threads start alone and people can join without changing the thread identity", () => {
  const t = createThread("An idea", "join");
  assert.equal(t.members.length, 1);
  assert.equal(t.scope, undefined);
  const shared = addMember(t, "Alex");
  assert.equal(shared.id, t.id);
  assert.equal(shared.members.length, 2);
  assert.equal(t.members.length, 1);
  assert.equal(
    transition(shared, "message", "member-2", "A suggestion").messages.at(-2)
      .author,
    "Alex",
  );
  assert.throws(() => addMember(shared, "Alex"));
  assert.throws(() => transition(shared, "build", "member-2"));
});
test("legacy saved threads migrate their participants without losing history", () => {
  const t = createThread("Legacy", "legacy");
  const { members: _members, ...rest } = t;
  const loaded = decode(
    JSON.stringify({ version: 1, threads: [{ ...rest, scope: "Team" }] }),
  );
  assert.equal(loaded[0].members[1].name, "Sam");
  assert.deepEqual(loaded[0].messages, t.messages);
  assert.equal(loaded[0].scope, undefined);
});
test("malformed participants cannot grant release permission", () => {
  const t = createThread("An idea", "bad");
  for (const members of [
    [],
    [{ id: "owner", name: "You", role: "reviewer" }],
    [...t.members, ...t.members],
  ]) {
    assert.equal(
      decode(JSON.stringify({ version: 2, threads: [{ ...t, members }] })),
      null,
    );
  }
});

test("released threads allow discussion without changing release or approval", () => {
  let t = transition(transition(transition(make(), "build", "owner"), "complete", "owner"), "review", "owner");
  t = transition(t, "release", "member-2");
  const next = transition(t, "message", "owner", "Thanks everyone");
  assert.equal(next.phase, "released");
  assert.equal(next.revision, t.revision);
  assert.equal(next.approvedRevision, t.approvedRevision);
  assert.deepEqual(next.records.releases, t.records.releases);
  assert.deepEqual(next.records.prototypes, t.records.prototypes);
  assert.deepEqual(next.records.approvals, t.records.approvals);
  assert.deepEqual(next.jobs, t.jobs);
  assert.equal(next.messages.at(-1).text, "Thanks everyone");
  assert.equal(next.records.events.at(-1).title, "Discussion continued");
  assert.ok(decode(encode([next])));
});
