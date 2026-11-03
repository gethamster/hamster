import test from "node:test";
import assert from "node:assert/strict";
import { displayTitle } from "./display-title.mjs";
import { historyTimeline } from "./history-timeline.mjs";

test("empty or blank titles fall back to the path, then the fallback word", () => {
  assert.equal(displayTitle({ title: "  Brief ", path: "docs/brief.md" }), "Brief");
  assert.equal(displayTitle({ title: "", path: "docs/brief.md" }), "docs/brief.md");
  assert.equal(displayTitle({ title: "   ", path: "  " }), "Untitled");
  assert.equal(displayTitle({ title: null }, "Document"), "Document");
  assert.equal(displayTitle(undefined), "Untitled");
});

test("history names an empty-title artifact by its path", () => {
  const at = "2026-11-02T10:00:00Z";
  const rows = historyTimeline([], [{ id: "a", title: "", path: "docs/criteria.md", at }]);
  assert.equal(rows[0].title, "docs/criteria.md created");
});
