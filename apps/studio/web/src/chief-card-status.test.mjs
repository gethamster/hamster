import test from "node:test";
import assert from "node:assert/strict";
import { cardStatusTone } from "./chief-card-status.mjs";
import { statusTone } from "./thread-list-presentation.mjs";

test("a thread row has the dot of the Threads page, whatever closed the thread", () => {
  const row = state => cardStatusTone(state, state);
  const page = (key, reason) => statusTone(key, reason && { reason, note: null });
  assert.deepEqual(["Closed", "Replaced", "Dropped"].map(row), [page("closed", "finished"), page("closed", "replaced"), page("closed", "dropped")]);
  assert.deepEqual(["Closed", "Replaced", "Dropped", "Finished"].map(row), ["done", "ended", "ended", "done"]);
  assert.deepEqual(["Needs you", "Waiting", "Idle", "Failed", "Done", "In progress", "Not started"].map(row),
    ["needs_you", "waiting", "idle", "failed", "done", "in_progress", "not_started"].map(key => page(key)));
  assert.equal(row("Waiting on Ada, Bo and 2 others"), "waiting");
  assert.deepEqual(["needs_you", "closed", "stopped", "cancelled", "completed", "merged", "error", "blocked", "needs_input", "paused", "record", "active", "something_new"].map(row),
    ["waiting", "ended", "ended", "ended", "done", "done", "attention", "waiting", "waiting", "waiting", undefined, undefined, undefined]);
});

test("a single thread's card follows the server's tone, then the thread's state", () => {
  assert.equal(cardStatusTone("Closed", "success", "finished"), "done");
  assert.equal(cardStatusTone("Closed", "neutral", "Closed"), "done");
  for (const state of ["stopped", "cancelled", "closed", undefined]) assert.equal(cardStatusTone("Closed", "neutral", state), "ended", state);
  assert.equal(cardStatusTone("Replaced", "neutral", "Replaced"), "ended");
  assert.equal(cardStatusTone("Waiting", "attention", "blocked"), "waiting");
  assert.equal(cardStatusTone("Failed", "danger", "error"), "attention");
  assert.equal(cardStatusTone("Idle", "neutral", "Idle"), "attention");
  assert.equal(cardStatusTone("Active", "info", "In progress"), undefined);
});

test("a decision has the dot Knowledge gives it, under any of its words", () => {
  const row = standing => cardStatusTone(standing, standing);
  assert.deepEqual(["proposed", "pending", "accepted", "accept", "approved"].map(row), ["waiting", "waiting", "done", "done", "done"]);
  for (const word of ["rejected", "reject", "declined", "superseded", "retired", "retire", "historical"]) assert.equal(row(word), "ended", word);
  assert.equal(row("reference"), undefined);
  assert.deepEqual([["Proposed", "attention"], ["Accepted", "success"], ["Rejected", "danger"], ["Superseded", "neutral"], ["Decision", "neutral"]].map(([label, tone]) => cardStatusTone(label, tone)),
    ["waiting", "done", "ended", "ended", undefined]);
});

test("any other status keeps the meaning of its tone, and a count or a kind has no dot", () => {
  assert.deepEqual([["2 waiting on you", "attention"], ["3 recent", "success"], ["Published", "success"], ["Sent", "success"]].map(([label, tone]) => cardStatusTone(label, tone)), ["waiting", "done", "done", "done"]);
  assert.deepEqual([["Published"], ["Sent"], ["Approved"], ["Completed"]].map(([label]) => cardStatusTone(label)), ["done", "done", "done", "done"]);
  for (const [label, tone] of [["3 waiting", "neutral"], ["5 threads", "neutral"], ["2 decisions", "info"], ["Saved draft", "info"], ["Ready", "info"], ["Message", "info"], ["Method", "neutral"]]) assert.equal(cardStatusTone(label, tone), undefined, label);
});
