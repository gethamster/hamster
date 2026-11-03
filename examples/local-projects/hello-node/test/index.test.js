const assert = require("node:assert/strict");
const test = require("node:test");
const { describeWait } = require("../index.js");

test("formats seconds and minutes", () => {
  assert.equal(describeWait(1000), "ready in 1 second");
  assert.equal(describeWait(90_000), "ready in 2 minutes");
});

test("refuses invalid waits", () => {
  assert.throws(() => describeWait(-1), RangeError);
  assert.throws(() => describeWait(Number.NaN), RangeError);
});
