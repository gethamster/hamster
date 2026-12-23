import test from "node:test";
import assert from "node:assert/strict";
import { timestampBefore } from "./chat-timestamp.mjs";
import { clockTime, dateAndTime, shortDate } from "./reader-dates.mjs";
import { eventTime } from "./thread-timeline.mjs";
import { foldSummary } from "./timeline-fold.mjs";

const now = new Date(2026, 11, 22, 20, 0);
const at = new Date(2026, 11, 21, 17, 32, 5).toISOString();
const lastYear = new Date(2025, 11, 21, 17, 32).toISOString();

test("each reader gets their own date order and 12 or 24 hour clock", () => {
  const read = locale => [shortDate(at, locale, now), dateAndTime(at, locale, now), clockTime(at, locale), eventTime(at, now, locale), timestampBefore(lastYear, undefined, now, locale)];
  assert.deepEqual(read("en-US"), ["Dec 21", "Dec 21, 5:32 PM", "5:32 PM", "Dec 21, 5:32 PM", "Sun, Dec 21, 2025, 5:32 PM"]);
  assert.deepEqual(read("en-GB"), ["21 Dec", "21 Dec, 17:32", "17:32", "21 Dec, 17:32", "Sun, 21 Dec 2025, 17:32"]);
  assert.deepEqual(read("de-DE"), ["21. Dez.", "21. Dez., 17:32", "17:32", "21. Dez., 17:32", "So., 21. Dez. 2025, 17:32"]);
});

test("the year shows only for another year, and a missing or bad time shows nothing", () => {
  assert.equal(shortDate(lastYear, "en-US", now), "Dec 21, 2025");
  assert.equal(dateAndTime(at, "en-GB", now, { second: "2-digit" }), "21 Dec, 17:32:05");
  for (const format of [shortDate, dateAndTime, clockTime]) assert.deepEqual([format(null), format(undefined), format("not a date")], ["", "", ""]);
});

test("a folded run's span follows the reader too", () => {
  const today = new Date(2026, 11, 22, 9, 5).toISOString();
  assert.match(foldSummary([{ kind: "sandbox", at }, { kind: "sandbox", at: today }], now, "en-GB"), /21 Dec, 17:32 – 0?9:05$/);
});
