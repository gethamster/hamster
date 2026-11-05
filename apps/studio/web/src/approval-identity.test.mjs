// Legacy fixture tests set their actor explicitly; production derives identity from auth.
import test from "node:test";
import assert from "node:assert/strict";
import { currentUserId, setCurrentUserId, canCurrentUserApproveRelease } from "./approval-identity.mjs";
import { createThread, addMember, transition } from "./workflow.mjs";
import { approveArtifact, jobsFor } from "./jobs.mjs";
setCurrentUserId("owner");
const review = (thread) => ["build", "complete", "review"].reduce((t, action) => transition(t, action, currentUserId), thread);

test("current user cannot approve an artifact assigned to a teammate", () => {
  const member = addMember(createThread("Calculator", "identity"), "Sam");
  const t = {...member,jobs:{...jobsFor(member),artifacts:[{id:"fixture-artifact",title:"Brief",body:"Requirements",approverId:"member-2",status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
  assert.throws(() => approveArtifact(t, t.jobs.artifacts[0].id, currentUserId), /requested approver/);
  assert.equal(t.jobs.artifacts[0].status, "pending");
});

test("current user can approve their own artifact", () => {
  const member = createThread("Calculator", "identity");
  const t = {...member,jobs:{...jobsFor(member),artifacts:[{id:"fixture-artifact",title:"Brief",body:"Requirements",approverId:currentUserId,status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
  assert.equal(approveArtifact(t, t.jobs.artifacts[0].id, currentUserId).jobs.artifacts[0].status, "approved");
});

test("release identity cannot substitute for a required reviewer", () => {
  const t = review(addMember(createThread("Calculator", "identity"), "Sam", "reviewer"));
  assert.equal(canCurrentUserApproveRelease(t), false);
  assert.throws(() => transition(t, "release", currentUserId), /not available/);
  assert.equal(t.records.releases.length, 0);
});

test("release permits current user once and waits for second approver", () => {
  const member = addMember(createThread("Calculator", "identity"), "Sam");
  const t = review({ ...member, jobs: { ...jobsFor(member), secondApprover: "member-2" } });
  assert.equal(canCurrentUserApproveRelease(t), true);
  const signed = transition(t, "release", currentUserId);
  assert.equal(canCurrentUserApproveRelease(signed), false);
  assert.equal(signed.phase, "review");
  assert.throws(() => transition(signed, "release", currentUserId));
});

test("single owner may approve only a current release review", () => {
  const t = createThread("Calculator", "identity");
  assert.equal(canCurrentUserApproveRelease(t), false);
  const ready = review(t);
  assert.equal(canCurrentUserApproveRelease(ready), true);
  assert.equal(canCurrentUserApproveRelease(transition(ready, "release", currentUserId)), false);
});
