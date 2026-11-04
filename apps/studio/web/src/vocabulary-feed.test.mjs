import test from "node:test";
import assert from "node:assert/strict";
import { describeChange, changeDetail, canUndo, names } from "./vocabulary-feed.mjs";

test("feed lines say who changed which term and how", () => {
  assert.equal(describeChange({ by: "System vocabulary", operation: "create", summary: { preferred: "Pitch" } }), "System vocabulary learned Pitch");
  assert.equal(describeChange({ by: "Sam", operation: "correct", summary: { preferred: "Pitch", before: "Brief" } }), "Sam corrected Pitch (was Brief)");
  assert.equal(changeDetail({ summary: { preferred: "Pitch", names: ["Pitch", "spec"] } }), "Names: spec");
  assert.equal(changeDetail({ summary: { anchor: "table:briefs" } }), "Anchor table:briefs");
});

test("undo is offered once to editors", () => {
  assert.equal(canUndo({ operation: "create" }, true), true);
  assert.equal(canUndo({ operation: "create", undoneAt: "x" }, true), false);
  assert.equal(canUndo({ operation: "undo" }, true), false);
  assert.equal(canUndo({ operation: "create" }, false), false);
  assert.deepEqual(names(" spec, pitch ,, "), ["spec", "pitch"]);
});
