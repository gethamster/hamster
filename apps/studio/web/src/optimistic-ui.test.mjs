import assert from "node:assert/strict";
import test from "node:test";
import {
  applyOptimisticThreadClosure,
  applyOptimisticChangeAction,
  applyOptimisticDecision,
} from "./optimistic-ui.mjs";

test("applyOptimisticThreadClosure closes and reopens without mutating the snapshot", () => {
  const original = {
    id: "t-1",
    state: "Open",
    teamWork: {
      attention: {
        stage: "Delivery",
        state: "Open",
        waitingFor: null,
        status: { key: "in_progress", label: "In progress", detail: null, waitingOn: null, action: null, closed: null },
      },
    },
  };

  const closed = applyOptimisticThreadClosure(original, "close", { reason: "finished", note: "Shipped" }, { id: "u-1", name: "Edwin" });
  assert.equal(closed.state, "Done");
  assert.equal(closed.teamWork.attention.status.key, "closed");
  assert.equal(closed.teamWork.attention.status.label, "Finished");
  assert.equal(closed.teamWork.attention.status.detail, "Shipped");
  assert.equal(closed.teamWork.attention.status.closed.reason, "finished");
  assert.equal(original.teamWork.attention.status.key, "in_progress", "original snapshot stays intact for rollback");

  const reopened = applyOptimisticThreadClosure(closed, "reopen", { reason: "Needs follow-up" });
  assert.equal(reopened.state, "Open");
  assert.equal(reopened.teamWork.attention.status.key, "in_progress");
  assert.equal(reopened.teamWork.attention.status.closed, null);
});

test("applyOptimisticChangeAction updates state and action flags immutably", () => {
  const pending = { id: "c-1", state: "pending", canApprove: true, canReview: true, canReject: true };
  const approved = applyOptimisticChangeAction(pending, "approve");
  assert.equal(approved.state, "merged");
  assert.equal(approved.canApprove, false);
  assert.equal(pending.state, "pending", "snapshot unchanged for rollback");

  const accepted = applyOptimisticChangeAction({ id: "c-2", state: "available", canReview: true }, "review");
  assert.equal(accepted.state, "pending");
  assert.equal(accepted.canReview, false);

  const rejected = applyOptimisticChangeAction(pending, "reject");
  assert.equal(rejected.state, "rejected");
  assert.equal(rejected.canReject, false);
});

test("applyOptimisticDecision transitions pending view immutably", () => {
  const view = { id: "d-1", state: "pending" };
  assert.equal(applyOptimisticDecision(view, "approve").state, "approved");
  assert.equal(applyOptimisticDecision(view, "decline").state, "declined");
  assert.equal(view.state, "pending", "snapshot unchanged for rollback");
});
