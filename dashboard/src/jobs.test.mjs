import test from "node:test";
import assert from "node:assert/strict";
import {
  createThread,
  addMember,
  transition,
  encode,
  decode,
} from "./workflow.mjs";
import {
  addContext,
  configureBuild,
  createArtifact,
  approveArtifact,
  setSecondApprover,
  collectSignoff,
  handoffContext,
} from "./jobs.mjs";
const ready = () =>
  transition(
    transition(createThread("A useful idea", "TEST"), "build", "owner"),
    "complete",
    "owner",
  );
test("linked context accepts web links, preserves identity, and roundtrips", () => {
  const t = createThread("Idea", "TEST");
  const next = addContext(t, "Design", "https://figma.com/file/example");
  assert.equal(t.jobs, undefined);
  assert.equal(
    decode(encode([next]))[0].jobs.context[0].url,
    "https://figma.com/file/example",
  );
  assert.throws(() => addContext(t, "Bad", "javascript:alert(1)"));
});
test("build setup supports existing app with optional repository", () => {
  const t = configureBuild(
    createThread("Idea", "TEST"),
    "existing",
    "Customer portal",
    "https://github.com/acme/portal",
    "notes",
  );
  assert.equal(decode(encode([t]))[0].jobs.build.app, "Customer portal");
  assert.equal(t.previewKind, "notes");
  assert.throws(() => configureBuild(t, "existing", "", "", "notes"));
});
test("artifacts require a known approver and preserve submitted content", () => {
  const t = addMember(createThread("Idea", "TEST"), "Sam");
  const drafted = createArtifact(
    t,
    "Pilot brief",
    "A focused pilot",
    "member-2",
  );
  assert.throws(() =>
    approveArtifact(drafted, drafted.jobs.artifacts[0].id, "owner"),
  );
  const approved = approveArtifact(
    drafted,
    drafted.jobs.artifacts[0].id,
    "member-2",
  );
  assert.equal(
    decode(encode([approved]))[0].jobs.artifacts[0].status,
    "approved",
  );
});
test("second approval requires owner and a distinct selected teammate on the same version", () => {
  let t = addMember(ready(), "Sam");
  t = setSecondApprover(t, "member-2");
  t = transition(t, "review", "owner");
  t = transition(t, "release", "owner");
  assert.equal(t.phase, "review");
  assert.equal(t.records.releases.length, 0);
  assert.equal(decode(encode([t]))[0].jobs.signoffs.length, 1);
  assert.throws(() => transition(t, "release", "owner"));
  t = transition(t, "release", "member-2");
  assert.equal(t.phase, "released");
  assert.equal(t.jobs.signoffs.length, 2);
  assert.equal(decode(encode([t]))[0].records.releases.length, 1);
});
test("feedback clears approvals, policy cannot change after a vote", () => {
  let t = setSecondApprover(addMember(ready(), "Sam"), "member-2");
  t = transition(transition(t, "review", "owner"), "release", "member-2");
  assert.throws(() => setSecondApprover(t, ""));
  t = transition(t, "message", "owner", "Make it simpler");
  assert.equal(t.jobs.signoffs.length, 0);
  assert.equal(t.revision, 2);
  assert.equal(decode(encode([t]))[0].jobs.secondApprover, "member-2");
});
test("release import rejects inconsistent, duplicate, and invalid-time signoffs", () => {
  let t = setSecondApprover(addMember(ready(), "Sam"), "member-2");
  t = transition(
    transition(transition(t, "review", "owner"), "release", "owner"),
    "release",
    "member-2",
  );
  const change = (mutate) => {
    const bad = JSON.parse(JSON.stringify(t));
    mutate(bad);
    return decode(JSON.stringify({ version: 3, threads: [bad] }));
  };
  assert.equal(
    change((t) => {
      t.records.approvals[0].signoffs[1].actor = "owner";
    }),
    null,
  );
  assert.equal(
    change((t) => {
      t.records.approvals[0].signoffs[1].at = "yesterday";
    }),
    null,
  );
  assert.equal(
    change((t) => {
      t.jobs.signoffs[1].at = "2025-01-01T00:00:00.000Z";
    }),
    null,
  );
  assert.equal(
    change((t) => {
      t.jobs.signoffs[1].revision = 99;
    }),
    null,
  );
});

test("approval rejects empty actor and assistant handoff carries linked work", () => {
  let t = addContext(
    createThread("Idea", "TEST"),
    "Design",
    "https://figma.com/file/example",
  );
  t = createArtifact(t, "Pilot plan", "Include the onboarding flow", "owner");
  assert.throws(() => collectSignoff(t, ""));
  const context = handoffContext(t);
  assert.match(context, /https:\/\/figma.com\/file\/example/);
  assert.match(context, /Pilot plan \(pending\)/);
  assert.match(context, /Include the onboarding flow/);
});
