import test from "node:test";
import assert from "node:assert/strict";
import { lineDiff } from "./line-diff.mjs";

test("a line diff keeps, removes and adds lines in order", () => {
  assert.deepEqual(lineDiff("a\nb\nc", "a\nB\nc\nd"), [
    { kind: "same", text: "a" }, { kind: "del", text: "b" }, { kind: "add", text: "B" },
    { kind: "same", text: "c" }, { kind: "add", text: "d" },
  ]);
  assert.deepEqual(lineDiff("", "x"), [{ kind: "add", text: "x" }]);
  assert.deepEqual(lineDiff("x", "x"), [{ kind: "same", text: "x" }]);
});
