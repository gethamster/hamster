import test from "node:test";
import assert from "node:assert/strict";
import { timestampBefore } from "./chat-timestamp.mjs";
import { clockTime, dateAndTime, relativeTime, shortDate } from "./reader-dates.mjs";
import { eventTime } from "./thread-timeline.mjs";
import { foldSummary } from "./timeline-fold.mjs";

const now = new Date(2026, 11, 22, 20, 0);
const at = new Date(2026, 11, 21, 17, 32, 5).toISOString();
const lastYear = new Date(2025, 11, 21, 17, 32).toISOString();

test("each reader gets their own date order and 12 or 24 hour clock", () => {
  const read = locale => [shortDate(at, locale, now), dateAndTime(at, locale, now), clockTime(at, locale), timestampBefore(lastYear, undefined, now, locale)];
  assert.deepEqual(read("en-US"), ["Dec 21", "Dec 21, 5:32 PM", "5:32 PM", "Sun, Dec 21, 2025, 5:32 PM"]);
  assert.deepEqual(read("en-GB"), ["21 Dec", "21 Dec, 17:32", "17:32", "Sun, 21 Dec 2025, 17:32"]);
  assert.deepEqual(read("de-DE"), ["21. Dez.", "21. Dez., 17:32", "17:32", "So., 21. Dez. 2025, 17:32"]);
  assert.deepEqual(read("ja-JP"), ["12月21日", "12月21日 17:32", "17:32", "2025年12月21日(日) 17:32"]);
});

test("the year shows only for another year, and a missing or bad time shows nothing", () => {
  assert.equal(shortDate(lastYear, "en-US", now), "Dec 21, 2025");
  assert.equal(dateAndTime(at, "en-GB", now, { second: "2-digit" }), "21 Dec, 17:32:05");
  for (const format of [shortDate, dateAndTime, clockTime]) assert.deepEqual([format(null), format(undefined), format("not a date")], ["", "", ""]);
});

test("at the turn of the year, only a date on the other side of it shows its year", () => {
  const before = new Date(2026, 11, 31, 23, 59), after = new Date(2027, 0, 1, 10, 30);
  assert.equal(shortDate(before, "en-US", before), "Dec 31");
  assert.equal(shortDate(before, "en-US", after), "Dec 31, 2026");
  assert.equal(dateAndTime(after, "en-GB", after), "1 Jan, 10:30");
  assert.equal(dateAndTime(after, "en-GB", before), "1 Jan 2027, 10:30");
});

test("a timeline line shows the clock today and the date with it on another day", () => {
  const today = new Date(2026, 11, 22, 9, 5).toISOString();
  assert.equal(eventTime(today, now), clockTime(today));
  assert.equal(eventTime(at, now), dateAndTime(at, undefined, now));
  assert.ok(foldSummary([{ kind: "sandbox", at }, { kind: "sandbox", at: today }], now).endsWith(`${eventTime(at, now)} – ${eventTime(today, now)}`));
});

test("a list says how long ago in whole minutes, hours and days, then the date", () => {
  const ago = minutes => relativeTime(new Date(now.getTime() - minutes * 60_000).toISOString(), now.getTime());
  assert.deepEqual([0.9, 1, 59.9, 60, 100, 60 * 23.9, 60 * 24, 60 * 24 * 29.9].map(ago), ["Just now", "1m ago", "59m ago", "1h ago", "1h ago", "23h ago", "1d ago", "29d ago"]);
  const old = new Date(2026, 10, 5, 12), older = new Date(2025, 10, 5, 12);
  assert.equal(relativeTime(old.toISOString(), now.getTime()), shortDate(old, undefined, now));
  assert.equal(relativeTime(older.toISOString(), now.getTime()), shortDate(older, undefined, now));
  assert.deepEqual([undefined, null, "not a date"].map(at => relativeTime(at)), ["", "", ""]);
});
