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

test("artifact reviews add, cancel, re-request and approve independently", async () => {
  const { artifactReviews, requestArtifactReview, cancelArtifactReview, validJobs } = await import('./jobs.mjs');
  const initial = createArtifact(addMember(addMember(createThread('Idea', 'REVIEWS'), 'Sam'), 'Alex'), 'Brief', 'Content', 'member-2');
  const id = initial.jobs.artifacts[0].id;
  const requested = requestArtifactReview(initial, id, 'member-3');
  assert.equal(artifactReviews(initial.jobs.artifacts[0]).length, 1);
  assert.equal(artifactReviews(requested.jobs.artifacts[0]).length, 2);
  assert.throws(() => requestArtifactReview(requested, id, 'member-3'));
  assert.throws(() => requestArtifactReview(requested, id, 'owner'));
  assert.throws(() => requestArtifactReview(requested, id, 'unknown'));
  assert.throws(() => approveArtifact(requested, id, 'owner'));
  const partial = approveArtifact(requested, id, 'member-2');
  assert.equal(partial.jobs.artifacts[0].status, 'pending');
  assert.throws(() => cancelArtifactReview(partial, id, 'member-2'));
  const complete = approveArtifact(partial, id, 'member-3');
  assert.equal(complete.jobs.artifacts[0].status, 'approved');
  assert.ok(decode(encode([complete])));
  const cancelled = cancelArtifactReview(initial, id, 'member-2');
  assert.equal(cancelled.jobs.artifacts[0].status, 'draft');
  assert.ok(validJobs(cancelled));
  assert.ok(decode(encode([cancelled])));
  const again = requestArtifactReview(cancelled, id, 'member-2');
  assert.deepEqual(artifactReviews(again.jobs.artifacts[0]).map(r => r.status), ['cancelled', 'pending']);
  assert.ok(validJobs(again));
  const bad = {...again, jobs: {...again.jobs, artifacts: [{...again.jobs.artifacts[0], status: 'approved'}]}};
  assert.equal(validJobs(bad), false);
  const duplicate = {...requested, jobs: {...requested.jobs, artifacts: [{...requested.jobs.artifacts[0], reviews: [...artifactReviews(requested.jobs.artifacts[0]), artifactReviews(requested.jobs.artifacts[0])[0]]}]}};
  assert.equal(validJobs(duplicate), false);
  const invalidTime = {...cancelled, jobs: {...cancelled.jobs, artifacts: [{...cancelled.jobs.artifacts[0], reviews: [{...artifactReviews(cancelled.jobs.artifacts[0])[0], cancelledAt: "invalid"}]}]}};
  assert.equal(validJobs(invalidTime), false);
  assert.throws(() => cancelArtifactReview(cancelled, id, 'member-2'));
  assert.throws(() => approveArtifact(cancelled, id, 'member-2'));
  const legacy = initial.jobs.artifacts[0];
  assert.equal(legacy.reviews, undefined);
  assert.equal(artifactReviews(legacy)[0].reviewerId, 'member-2');
  assert.ok(validJobs(initial));
});
