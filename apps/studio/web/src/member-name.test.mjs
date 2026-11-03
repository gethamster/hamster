import test from "node:test";
import assert from "node:assert/strict";
import { memberName } from "./member-name.mjs";
import { historyTimeline } from "./history-timeline.mjs";

test("members resolve by id; anyone else gets a generic label, never their id", () => {
  const members = [{ id: "u1", name: "Ada" }];
  assert.equal(memberName(members, "u1"), "Ada");
  assert.equal(memberName(members, "gone"), "An authorized teammate");
  assert.equal(memberName(undefined, "gone", "an authorized teammate"), "an authorized teammate");
});

test("history names a departed reviewer and approver generically", () => {
  const at = "2026-11-02T10:00:00Z";
  const file = { id: "a", title: "Brief", at, versions: [{ id: "a", title: "Brief", version: 1, reviews: [{ reviewerId: "gone", status: "approved", approvedAt: at }] }] };
  const rows = historyTimeline([], [file], [], { members: [], signoffs: [{ actor: "gone", revision: 2, at }] });
  const titles = rows.map((row) => row.title);
  assert.ok(titles.includes("An authorized teammate approved Brief v1"));
  assert.ok(titles.includes("An authorized teammate approved release v2"));
  assert.ok(titles.every((title) => !title.includes("gone")));
});
