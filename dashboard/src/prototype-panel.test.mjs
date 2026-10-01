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
