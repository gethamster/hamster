import test from "node:test";
import assert from "node:assert/strict";
import { CHIEF_SLOW_NOTICE_MS, formatElapsed, formatChiefProgressLabel } from "./chief-progress.ts";

test("formatElapsed renders seconds and minutes compactly", () => {
  assert.equal(formatElapsed(0), "0s");
  assert.equal(formatElapsed(14_999), "14s");
  assert.equal(formatElapsed(15_000), "15s");
  assert.equal(formatElapsed(60_000), "1m");
  assert.equal(formatElapsed(72_500), "1m 12s");
});

test("formatChiefProgressLabel adds a slow-turn notice only at or past 15s", () => {
  assert.equal(formatChiefProgressLabel("Working on it…", CHIEF_SLOW_NOTICE_MS - 1), "Working on it…");
  assert.equal(
    formatChiefProgressLabel("Working on it…", CHIEF_SLOW_NOTICE_MS),
    "Taking longer than usual (15s)…",
  );
  assert.equal(
    formatChiefProgressLabel("Reading open threads…", 10_000),
    "Reading open threads…",
  );
  assert.equal(
    formatChiefProgressLabel("Reading open threads…", 23_000),
    "Reading open threads — taking longer than usual (23s)…",
  );
});
