import { test } from "node:test";
import assert from "node:assert/strict";
import { timestampBefore } from "./chat-timestamp.mjs";

const now = new Date(2026, 10, 18, 15, 0);
const at = (...parts) => new Date(...parts).toISOString();

test("separators follow the iMessage gap and day rules", () => {
  assert.equal(timestampBefore(at(2026, 10, 18, 10, 32), undefined, now), "Today at 10:32 AM");
  assert.equal(timestampBefore(at(2026, 10, 18, 10, 36), at(2026, 10, 18, 10, 32), now), null);
  assert.equal(timestampBefore(at(2026, 10, 18, 10, 40), at(2026, 10, 18, 10, 32), now), "10:40 AM");
  assert.equal(timestampBefore(at(2026, 10, 18, 9, 0), at(2026, 10, 17, 23, 0), now), "Today at 9:00 AM");
  assert.equal(timestampBefore(at(2026, 10, 17, 21, 5), undefined, now), "Yesterday at 9:05 PM");
  assert.equal(timestampBefore(at(2026, 10, 14, 8, 0), undefined, now), "Saturday 8:00 AM");
  assert.equal(timestampBefore(at(2026, 1, 9, 10, 32), undefined, now), "Mon 9 Feb, 10:32 AM");
  assert.equal(timestampBefore("not a date", undefined, now), null);
});
