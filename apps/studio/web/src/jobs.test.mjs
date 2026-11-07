import test from "node:test";
import assert from "node:assert/strict";
import {
  jobsFor,
  collectSignoff,
  clearSignoffs,
  handoffContext,
  validJobs,
} from "./jobs.mjs";
const owner = { id: "owner", name: "You", role: "owner" };
const sam = { id: "member-2", name: "Sam", role: "member" };
const alex = { id: "member-3", name: "Alex", role: "member" };
const thread = (members = [owner], extra = {}) => ({ id: "TEST", title: "A useful idea", brief: "A useful idea", stage: "Review the prototype",
  phase: "prototype", revision: 1, approvedRevision: null, feedback: "", members, records: { artifacts: [], approvals: [] }, ...extra });
// Revision 1 in release review, with Sam chosen as the second approver.
const inReview = () => {
  const t = thread([owner, sam], { phase: "review", approvedRevision: 1 });
  return { ...t, jobs: { ...jobsFor(t), secondApprover: "member-2" } };
};
const decidedAt = "2026-10-01T16:05:00.000Z";
const decision = (reviewerId, status, comment = "") => ({ reviewerId, status, at: "2026-10-01T16:00:00.000Z", comment,
  ...(status !== "pending" ? { decidedAt } : {}), ...(status === "approved" ? { approvedAt: decidedAt } : {}) });
const withReviews = (t, status, reviews) => ({ ...t, jobs: { ...t.jobs, artifacts: [{ ...t.jobs.artifacts[0], status, reviews,
  ...(status === "approved" ? { approvedAt: decidedAt } : {}) }] } });
test("approved artifacts keep their submitted content valid once saved", () => {
  const t = thread([owner, sam]);
  const drafted = {...t,jobs:{...jobsFor(t),artifacts:[{id:"fixture-artifact",title:"Pilot brief",body:"A focused pilot",approverId:"member-2",status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
  const approved = withReviews(drafted, "approved", [decision("member-2", "approved")]);
  assert.ok(validJobs(JSON.parse(JSON.stringify(approved))));
});
test("second approval requires owner and a distinct selected teammate on the same version", () => {
  let t = collectSignoff(inReview(), "owner");
  assert.equal(t.jobs.signoffs.length, 1);
  assert.ok(validJobs(t));
  assert.throws(() => collectSignoff(t, "owner"));
  assert.throws(() => collectSignoff({ ...t, revision: 2 }, "member-2"));
  t = collectSignoff(t, "member-2");
  assert.deepEqual(t.jobs.signoffs.map((s) => s.actor), ["owner", "member-2"]);
});
test("feedback clears approvals while retaining saved policy", () => {
  const t = clearSignoffs(collectSignoff(collectSignoff(inReview(), "owner"), "member-2"));
  assert.equal(t.jobs.signoffs.length, 0);
  assert.equal(t.jobs.secondApprover, "member-2");
  const bare = thread();
  assert.equal(clearSignoffs(bare), bare);
});
test("release import rejects inconsistent, duplicate, and invalid-time signoffs", () => {
  const signed = collectSignoff(collectSignoff(inReview(), "owner"), "member-2");
  const t = { ...signed, phase: "released", records: { ...signed.records, approvals: [{ revision: 1, status: "approved", signoffs: signed.jobs.signoffs }] } };
  assert.ok(validJobs(t));
  const change = (mutate) => {
    const bad = JSON.parse(JSON.stringify(t));
    mutate(bad);
    return validJobs(bad);
  };
  assert.equal(change((t) => { t.records.approvals[0].signoffs[1].actor = "owner"; }), false);
  assert.equal(change((t) => { t.records.approvals[0].signoffs[1].at = "yesterday"; }), false);
  assert.equal(change((t) => { t.jobs.signoffs[1].at = "2025-01-01T00:00:00.000Z"; }), false);
  assert.equal(change((t) => { t.jobs.signoffs[1].revision = 99; }), false);
});

test("approval rejects empty actor and assistant handoff carries linked work", () => {
  let t = thread();
  t = { ...t, jobs: { context: [{ id: "design", label: "Design", url: "https://figma.com/file/example" }], artifacts: [], build: { mode: "new", app: "", repository: "" }, secondApprover: "", signoffs: [] } };
  t = {...t,jobs:{...jobsFor(t),artifacts:[{id:"fixture-artifact",title:"Pilot plan",body:"Include the onboarding flow",approverId:"owner",status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
  assert.throws(() => collectSignoff(t, ""));
  const context = handoffContext(t);
  assert.match(context, /https:\/\/figma.com\/file\/example/);
  assert.match(context, /Pilot plan \(pending\)/);
  assert.match(context, /Include the onboarding flow/);
});

test("stored artifact reviews approve independently and reject malformed records", async () => {
  const { artifactReviews } = await import('./jobs.mjs');
  const member = thread([owner, sam, alex]);
  const initial = {...member,jobs:{...jobsFor(member),artifacts:[{id:"fixture-artifact",title:'Brief',body:'Content',approverId:'member-2',status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
  const id = initial.jobs.artifacts[0].id;
  const requested = {...initial,jobs:{...initial.jobs,artifacts:[{...initial.jobs.artifacts[0],reviews:[...artifactReviews(initial.jobs.artifacts[0]),{reviewerId:'member-3',status:'pending',at:'2026-10-01T16:00:00.000Z'}]}]}};
  assert.equal(artifactReviews(initial.jobs.artifacts[0]).length, 1);
  assert.equal(artifactReviews(requested.jobs.artifacts[0]).length, 2);
  const partial = withReviews(requested, 'pending', [decision('member-2', 'approved'), decision('member-3', 'pending')]);
  assert.ok(validJobs(partial));
  assert.equal(validJobs(withReviews(requested, 'approved', partial.jobs.artifacts[0].reviews)), false);
  const complete = withReviews(requested, 'approved', [decision('member-2', 'approved'), decision('member-3', 'approved')]);
  assert.ok(validJobs(complete));
  const cancelled = {...initial,jobs:{...initial.jobs,artifacts:[{...initial.jobs.artifacts[0],status:'draft',reviews:[{reviewerId:'member-2',status:'cancelled',at:'2026-10-01T16:00:00.000Z',cancelledAt:'2026-10-01T16:01:00.000Z'}]}]}};
  assert.equal(cancelled.jobs.artifacts[0].status, 'draft');
  assert.ok(validJobs(cancelled));
  const again = {...cancelled,jobs:{...cancelled.jobs,artifacts:[{...cancelled.jobs.artifacts[0],status:'pending',reviews:[...cancelled.jobs.artifacts[0].reviews,{reviewerId:'member-2',status:'pending',at:'2026-10-01T16:02:00.000Z'}]}]}};
  assert.deepEqual(artifactReviews(again.jobs.artifacts[0]).map(r => r.status), ['cancelled', 'pending']);
  assert.ok(validJobs(again));
  const bad = {...again, jobs: {...again.jobs, artifacts: [{...again.jobs.artifacts[0], status: 'approved'}]}};
  assert.equal(validJobs(bad), false);
  const duplicate = {...requested, jobs: {...requested.jobs, artifacts: [{...requested.jobs.artifacts[0], reviews: [...artifactReviews(requested.jobs.artifacts[0]), artifactReviews(requested.jobs.artifacts[0])[0]]}]}};
  assert.equal(validJobs(duplicate), false);
  const invalidTime = {...cancelled, jobs: {...cancelled.jobs, artifacts: [{...cancelled.jobs.artifacts[0], reviews: [{...artifactReviews(cancelled.jobs.artifacts[0])[0], cancelledAt: "invalid"}]}]}};
  assert.equal(validJobs(invalidTime), false);
  const legacy = initial.jobs.artifacts[0];
  assert.equal(legacy.reviews, undefined);
  assert.equal(artifactReviews(legacy)[0].reviewerId, 'member-2');
  assert.ok(validJobs(initial));
});

test("review persistence rejects malformed comments and decision times", async () => {
  const member = thread([owner, sam]);
  const initial = {...member,jobs:{...jobsFor(member),artifacts:[{id:"fixture-artifact",title:'Brief',body:'Content',approverId:'member-2',status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
  const next = withReviews(initial, 'pending', [decision('member-2', 'changes_requested', 'Please revise')]);
  assert.ok(validJobs(next));
  const badReview = (patch) => ({ ...next, jobs: { ...next.jobs, artifacts: [{ ...next.jobs.artifacts[0], reviews: [{ ...next.jobs.artifacts[0].reviews[0], ...patch }] }] } });
  for (const patch of [{ comment: 5 }, { comment: 'x'.repeat(5001) }, { decidedAt: 'yesterday' }, { decidedAt: undefined }, { approvedAt: new Date().toISOString() }]) {
    assert.equal(validJobs(badReview(patch)), false);
  }
});
