import assert from "node:assert/strict";
import test from "node:test";
import { lineDiff } from "./line-diff.mjs";

test("lineDiff handles empty and identical texts in O(n)", () => {
  assert.deepEqual(lineDiff("", ""), []);
  assert.deepEqual(lineDiff("alpha\nbeta\ngamma", "alpha\nbeta\ngamma"), [
    { kind: "same", text: "alpha" },
    { kind: "same", text: "beta" },
    { kind: "same", text: "gamma" },
  ]);
});

test("lineDiff handles pure insertions and pure deletions", () => {
  assert.deepEqual(lineDiff("", "one\ntwo"), [
    { kind: "add", text: "one" },
    { kind: "add", text: "two" },
  ]);
  assert.deepEqual(lineDiff("one\ntwo", ""), [
    { kind: "del", text: "one" },
    { kind: "del", text: "two" },
  ]);
  assert.deepEqual(lineDiff("header\nfooter", "header\ninserted\nfooter"), [
    { kind: "same", text: "header" },
    { kind: "add", text: "inserted" },
    { kind: "same", text: "footer" },
  ]);
  assert.deepEqual(lineDiff("header\nremoved\nfooter", "header\nfooter"), [
    { kind: "same", text: "header" },
    { kind: "del", text: "removed" },
    { kind: "same", text: "footer" },
  ]);
});

test("lineDiff handles repeated boundary lines without prefix/suffix overlap", () => {
  assert.deepEqual(lineDiff("x\nx", "x"), [
    { kind: "same", text: "x" },
    { kind: "del", text: "x" },
  ]);
  assert.deepEqual(lineDiff("x", "x\nx"), [
    { kind: "same", text: "x" },
    { kind: "add", text: "x" },
  ]);
  assert.deepEqual(lineDiff("x\nx\nx", "x\nx"), [
    { kind: "same", text: "x" },
    { kind: "same", text: "x" },
    { kind: "del", text: "x" },
  ]);
});

test("lineDiff computes exact minimal diff for a 2,500-line doc with a 2-line middle edit", () => {
  const beforeLines = Array.from({ length: 2500 }, (_, i) => `line-${i}`);
  const afterLines = [...beforeLines];
  afterLines[1250] = "line-1250-updated";
  afterLines[1251] = "line-1251-updated";

  const result = lineDiff(beforeLines.join("\n"), afterLines.join("\n"));
  const added = result.filter(item => item.kind === "add");
  const removed = result.filter(item => item.kind === "del");
  const same = result.filter(item => item.kind === "same");

  assert.equal(same.length, 2498);
  assert.deepEqual(removed, [
    { kind: "del", text: "line-1250" },
    { kind: "del", text: "line-1251" },
  ]);
  assert.deepEqual(added, [
    { kind: "add", text: "line-1250-updated" },
    { kind: "add", text: "line-1251-updated" },
  ]);
});

test("lineDiff preserves unchanged prefix and suffix when changed middle exceeds MAX_CELLS", () => {
  const beforeLines = [
    "shared-head-1",
    "shared-head-2",
    ...Array.from({ length: 2100 }, (_, i) => `old-mid-${i}`),
    "shared-tail-1",
    "shared-tail-2",
  ];
  const afterLines = [
    "shared-head-1",
    "shared-head-2",
    ...Array.from({ length: 2100 }, (_, i) => `new-mid-${i}`),
    "shared-tail-1",
    "shared-tail-2",
  ];

  const result = lineDiff(beforeLines.join("\n"), afterLines.join("\n"));
  assert.deepEqual(result.slice(0, 2), [
    { kind: "same", text: "shared-head-1" },
    { kind: "same", text: "shared-head-2" },
  ]);
  assert.deepEqual(result.slice(-2), [
    { kind: "same", text: "shared-tail-1" },
    { kind: "same", text: "shared-tail-2" },
  ]);
  assert.equal(result.filter(item => item.kind === "del").length, 2100);
  assert.equal(result.filter(item => item.kind === "add").length, 2100);
});
