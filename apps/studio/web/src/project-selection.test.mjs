import test from "node:test";
import assert from "node:assert/strict";
import { availableProject, projectSelectionKey } from "./project-selection.mjs";

test("project selection is isolated by user and organization", () => {
  assert.notEqual(projectSelectionKey("alice", "one"), projectSelectionKey("bob", "one"));
  assert.notEqual(projectSelectionKey("alice", "one"), projectSelectionKey("alice", "two"));
});
test("selection retains available projects and drops removed ones", () => {
  const projects = [{ id: "one" }, { id: "two" }];
  assert.equal(availableProject("two", projects), "two");
  assert.equal(availableProject("removed", projects), "one");
  assert.equal(availableProject("one", []), "");
});
