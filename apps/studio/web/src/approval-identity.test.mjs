// Legacy fixture tests set their actor explicitly; production derives identity from auth.
import test from "node:test";
import assert from "node:assert/strict";
import { currentUserId, setCurrentUserId } from "./approval-identity.mjs";
import { createThread, addMember, transition } from "./workflow.mjs";
import { jobsFor } from "./jobs.mjs";
setCurrentUserId("owner");
const review = (thread) => ["build", "complete", "review"].reduce((t, action) => transition(t, action, currentUserId), thread);

test("release identity cannot substitute for a required reviewer", () => {
  const t = review(addMember(createThread("Calculator", "identity"), "Sam", "reviewer"));
  assert.throws(() => transition(t, "release", currentUserId), /not available/);
  assert.equal(t.records.releases.length, 0);
});

test("release permits current user once and waits for second approver", () => {
  const member = addMember(createThread("Calculator", "identity"), "Sam");
  const t = review({ ...member, jobs: { ...jobsFor(member), secondApprover: "member-2" } });
  const signed = transition(t, "release", currentUserId);
  assert.equal(signed.phase, "review");
  assert.throws(() => transition(signed, "release", currentUserId));
});
