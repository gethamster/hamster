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
  approveArtifact,
  jobsFor,
  collectSignoff,
  handoffContext,
} from "./jobs.mjs";
const ready = () =>
  transition(
    transition(createThread("A useful idea", "TEST"), "build", "owner"),
    "complete",
    "owner",
  );
test("artifacts require a known approver and preserve submitted content", () => {
  const t = addMember(createThread("Idea", "TEST"), "Sam");
  const drafted = {...t,jobs:{...jobsFor(t),artifacts:[{id:"fixture-artifact",title:"Pilot brief",body:"A focused pilot",approverId:"member-2",status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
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
  t = { ...t, jobs: { ...jobsFor(t), secondApprover: "member-2" } };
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
test("feedback clears approvals while retaining saved policy", () => {
  let t = addMember(ready(), "Sam");
  t = { ...t, jobs: { ...jobsFor(t), secondApprover: "member-2" } };
  t = transition(transition(t, "review", "owner"), "release", "member-2");
  t = transition(t, "message", "owner", "Make it simpler");
  assert.equal(t.jobs.signoffs.length, 0);
  assert.equal(t.revision, 2);
  assert.equal(decode(encode([t]))[0].jobs.secondApprover, "member-2");
});
test("release import rejects inconsistent, duplicate, and invalid-time signoffs", () => {
  let t = addMember(ready(), "Sam");
  t = { ...t, jobs: { ...jobsFor(t), secondApprover: "member-2" } };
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
  let t = createThread("Idea", "TEST");
  t = { ...t, jobs: { context: [{ id: "design", label: "Design", url: "https://figma.com/file/example" }], artifacts: [], build: { mode: "new", app: "", repository: "" }, secondApprover: "", signoffs: [] } };
  t = {...t,jobs:{...jobsFor(t),artifacts:[{id:"fixture-artifact",title:"Pilot plan",body:"Include the onboarding flow",approverId:"owner",status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
  assert.throws(() => collectSignoff(t, ""));
  const context = handoffContext(t);
  assert.match(context, /https:\/\/figma.com\/file\/example/);
  assert.match(context, /Pilot plan \(pending\)/);
  assert.match(context, /Include the onboarding flow/);
});

test("stored artifact reviews approve independently and reject malformed records", async () => {
  const { artifactReviews, validJobs } = await import('./jobs.mjs');
  const member = addMember(addMember(createThread('Idea', 'REVIEWS'), 'Sam'), 'Alex');
  const initial = {...member,jobs:{...jobsFor(member),artifacts:[{id:"fixture-artifact",title:'Brief',body:'Content',approverId:'member-2',status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
  const id = initial.jobs.artifacts[0].id;
  const requested = {...initial,jobs:{...initial.jobs,artifacts:[{...initial.jobs.artifacts[0],reviews:[...artifactReviews(initial.jobs.artifacts[0]),{reviewerId:'member-3',status:'pending',at:'2026-10-01T16:00:00.000Z'}]}]}};
  assert.equal(artifactReviews(initial.jobs.artifacts[0]).length, 1);
  assert.equal(artifactReviews(requested.jobs.artifacts[0]).length, 2);
  assert.throws(() => approveArtifact(requested, id, 'owner'));
  const partial = approveArtifact(requested, id, 'member-2');
  assert.equal(partial.jobs.artifacts[0].status, 'pending');
  const complete = approveArtifact(partial, id, 'member-3');
  assert.equal(complete.jobs.artifacts[0].status, 'approved');
  assert.ok(decode(encode([complete])));
  const cancelled = {...initial,jobs:{...initial.jobs,artifacts:[{...initial.jobs.artifacts[0],status:'draft',reviews:[{reviewerId:'member-2',status:'cancelled',at:'2026-10-01T16:00:00.000Z',cancelledAt:'2026-10-01T16:01:00.000Z'}]}]}};
  assert.equal(cancelled.jobs.artifacts[0].status, 'draft');
  assert.ok(validJobs(cancelled));
  assert.ok(decode(encode([cancelled])));
  const again = {...cancelled,jobs:{...cancelled.jobs,artifacts:[{...cancelled.jobs.artifacts[0],status:'pending',reviews:[...cancelled.jobs.artifacts[0].reviews,{reviewerId:'member-2',status:'pending',at:'2026-10-01T16:02:00.000Z'}]}]}};
  assert.deepEqual(artifactReviews(again.jobs.artifacts[0]).map(r => r.status), ['cancelled', 'pending']);
  assert.ok(validJobs(again));
  const bad = {...again, jobs: {...again.jobs, artifacts: [{...again.jobs.artifacts[0], status: 'approved'}]}};
  assert.equal(validJobs(bad), false);
  const duplicate = {...requested, jobs: {...requested.jobs, artifacts: [{...requested.jobs.artifacts[0], reviews: [...artifactReviews(requested.jobs.artifacts[0]), artifactReviews(requested.jobs.artifacts[0])[0]]}]}};
  assert.equal(validJobs(duplicate), false);
  const invalidTime = {...cancelled, jobs: {...cancelled.jobs, artifacts: [{...cancelled.jobs.artifacts[0], reviews: [{...artifactReviews(cancelled.jobs.artifacts[0])[0], cancelledAt: "invalid"}]}]}};
  assert.equal(validJobs(invalidTime), false);
  assert.throws(() => approveArtifact(cancelled, id, 'member-2'));
  const legacy = initial.jobs.artifacts[0];
  assert.equal(legacy.reviews, undefined);
  assert.equal(artifactReviews(legacy)[0].reviewerId, 'member-2');
  assert.ok(validJobs(initial));
});

test("reviewers can revise and withdraw their own decision with comments", async () => {
  const { setArtifactReview, artifactReviews } = await import('./jobs.mjs');
  const member = addMember(addMember(createThread('Idea', 'DECISIONS'), 'Sam'), 'Alex');
  const initial = {...member,jobs:{...jobsFor(member),artifacts:[{id:"fixture-artifact",title:'Brief',body:'Content',approverId:'member-2',status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
  const id = initial.jobs.artifacts[0].id;
  const singleApproved = setArtifactReview(initial, id, 'member-2', 'approved', 'Ready');
  assert.equal(singleApproved.jobs.artifacts[0].status, 'approved');
  const singleWithdrawn = setArtifactReview(singleApproved, id, 'member-2', 'pending');
  assert.equal(singleWithdrawn.jobs.artifacts[0].status, 'pending');
  assert.equal(singleWithdrawn.jobs.artifacts[0].approvedAt, undefined);
  assert.ok(decode(encode([singleWithdrawn])));
  const requested = {...initial,jobs:{...initial.jobs,artifacts:[{...initial.jobs.artifacts[0],reviews:[...artifactReviews(initial.jobs.artifacts[0]),{reviewerId:'member-3',status:'pending',at:'2026-10-01T16:00:00.000Z'}]}]}};
  const approved = setArtifactReview(requested, id, 'member-2', 'approved', 'Looks good');
  assert.equal(artifactReviews(initial.jobs.artifacts[0])[0].status, 'pending');
  const changed = setArtifactReview(approved, id, 'member-2', 'changes_requested', 'Fix the totals');
  const reviews = artifactReviews(changed.jobs.artifacts[0]);
  assert.equal(reviews[0].comment, 'Fix the totals');
  assert.equal(reviews[0].approvedAt, undefined);
  assert.ok(reviews[0].decidedAt);
  assert.equal(reviews[1].status, 'pending');
  assert.equal(changed.jobs.artifacts[0].status, 'pending');
  assert.deepEqual(decode(encode([changed]))[0].jobs.artifacts, changed.jobs.artifacts);
  const withdrawn = setArtifactReview(changed, id, 'member-2', 'pending', '');
  assert.equal(artifactReviews(withdrawn.jobs.artifacts[0])[0].decidedAt, undefined);
  assert.equal(artifactReviews(withdrawn.jobs.artifacts[0])[0].comment, '');
  assert.ok(decode(encode([withdrawn])));
  assert.throws(() => setArtifactReview(changed, id, 'owner', 'approved', ''));
  assert.throws(() => setArtifactReview(changed, id, 'unknown', 'approved', ''));
  const cancelled = {...withdrawn,jobs:{...withdrawn.jobs,artifacts:[{...withdrawn.jobs.artifacts[0],reviews:withdrawn.jobs.artifacts[0].reviews.map(review=>review.reviewerId === 'member-2' ? {...review,status:'cancelled',cancelledAt:'2026-10-01T16:01:00.000Z'} : review)}]}};
  assert.throws(() => setArtifactReview(cancelled, id, 'member-2', 'approved', ''));
  assert.throws(() => setArtifactReview(changed, id, 'member-2', 'approved', 'x'.repeat(5001)));
  assert.throws(() => setArtifactReview(changed, id, 'member-2', 'cancelled', ''));
  assert.throws(() => setArtifactReview(changed, id, 'member-2', 'approved', {}));
});

test("review persistence rejects malformed comments and decision times", async () => {
  const { setArtifactReview } = await import('./jobs.mjs');
  const member = addMember(createThread('Idea', 'VALIDATION'), 'Sam');
  const initial = {...member,jobs:{...jobsFor(member),artifacts:[{id:"fixture-artifact",title:'Brief',body:'Content',approverId:'member-2',status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
  const next = setArtifactReview(initial, initial.jobs.artifacts[0].id, 'member-2', 'changes_requested', 'Please revise');
  const badReview = (patch) => ({ ...next, jobs: { ...next.jobs, artifacts: [{ ...next.jobs.artifacts[0], reviews: [{ ...next.jobs.artifacts[0].reviews[0], ...patch }] }] } });
  for (const patch of [{ comment: 5 }, { comment: 'x'.repeat(5001) }, { decidedAt: 'yesterday' }, { decidedAt: undefined }, { approvedAt: new Date().toISOString() }]) {
    assert.equal(decode(JSON.stringify({ version: 3, threads: [badReview(patch)] })), null);
  }
});
