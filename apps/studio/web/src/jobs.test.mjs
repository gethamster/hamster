import test from "node:test";
import assert from "node:assert/strict";
import { artifactReviews, handoffContext, jobsFor } from "./jobs.mjs";
const owner = { id: "owner", name: "You", role: "owner" };
const thread = { id: "TEST", title: "A useful idea", brief: "A useful idea", stage: "Review the prototype",
  phase: "prototype", revision: 1, approvedRevision: null, feedback: "", members: [owner], records: { artifacts: [] } };

test("assistant handoff carries linked work", () => {
  const t = { ...thread, jobs: { ...jobsFor(thread), context: [{ id: "design", label: "Design", url: "https://figma.com/file/example" }],
    artifacts: [{ id: "fixture-artifact", title: "Pilot plan", body: "Include the onboarding flow", approverId: "owner", status: "pending", at: "2026-10-01T16:00:00.000Z" }] } };
  const context = handoffContext(t);
  assert.match(context, /https:\/\/figma.com\/file\/example/);
  assert.match(context, /Pilot plan \(pending\)/);
  assert.match(context, /Include the onboarding flow/);
});

test("an artifact's reviews are its stored ones, or its single legacy approver", () => {
  const legacy = { id: "fixture-artifact", title: "Brief", body: "Content", approverId: "member-2", status: "pending", at: "2026-10-01T16:00:00.000Z" };
  assert.deepEqual(artifactReviews(legacy), [{ reviewerId: "member-2", status: "pending", at: legacy.at }]);
  const reviews = [{ reviewerId: "member-2", status: "cancelled", at: legacy.at }, { reviewerId: "member-2", status: "pending", at: "2026-10-01T16:02:00.000Z" }];
  assert.deepEqual(artifactReviews({ ...legacy, reviews }).map(r => r.status), ["cancelled", "pending"]);
});
