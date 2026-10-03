import test from "node:test";
import assert from "node:assert/strict";
import { prototypeInfo } from "./prototype-panel.mjs";

test("source files describe the app actually shown, with a safe fallback", () => {
  assert.deepEqual(prototypeInfo("calculator").files, [
    "Calculator.tsx",
    "calculator-state.mjs",
    "calculator.css",
  ]);
  assert.deepEqual(prototypeInfo("notes").files, [
    "ExtraPreviews.tsx",
    "Preview.tsx",
  ]);
  assert.equal(prototypeInfo("estimate").name, "Project estimate");
  assert.equal(prototypeInfo("unknown").name, "Project estimate");
  assert.equal(prototypeInfo().name, "Ideas inbox");
});
test("feedback is distinguished from implemented preview behavior", () => {
  const info = prototypeInfo("calculator", "Add scientific functions");
  assert.equal(info.request, "Add scientific functions");
  assert.doesNotMatch(info.summary, /scientific/);
  assert.equal(prototypeInfo("calculator").request, "");
});

test("changes group relevant files under meaningful summaries", () => {
  for (const kind of ["calculator", "ideas", "notes", "estimate"]) {
    const info = prototypeInfo(kind);
    assert.ok(info.changes.length >= 2);
    assert.equal(new Set(info.changes.map((change) => change.id)).size, info.changes.length);
    for (const change of info.changes) {
      assert.ok(change.title.length > 0);
      assert.ok(change.summary.length > 20);
      assert.ok(change.files.length > 0);
      assert.ok(change.files.every((file) => info.files.includes(file)));
    }
  }
});

test("change summaries do not claim feedback is implemented and cannot mutate defaults", () => {
  const info = prototypeInfo("calculator", "Add scientific functions");
  assert.doesNotMatch(JSON.stringify(info.changes), /scientific/);
  info.changes[0].files.push("unrelated.ts");
  info.changes[0].summary = "Changed";
  const fresh = prototypeInfo("calculator");
  assert.ok(!fresh.changes[0].files.includes("unrelated.ts"));
  assert.notEqual(fresh.changes[0].summary, "Changed");
});
