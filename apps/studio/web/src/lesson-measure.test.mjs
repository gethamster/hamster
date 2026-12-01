import test from "node:test";
import assert from "node:assert/strict";
import { lessonMeasureLines } from "./lesson-measure.mjs";

test("a measured lesson reads as plain counts with what to look at", () => {
  const measured = lessonMeasureLines({
    threads: { served: 4, servedToDeliveries: 3, servedToLocalSessions: 1, opened: 3, cited: 1 },
    ended: { merged: 1, rejected: 2, reworked: 2, deliveryFailed: 1, retried: 1 },
    worthALook: [{ reason: "failures", text: "3 of the 4 threads it was served to had a rejected change or a failed delivery." }],
    note: "Counts of threads.",
  });
  assert.deepEqual(measured.lines, [
    "Served to 4 threads (3 by delivery, 1 by local sessions).",
    "Opened on 3 threads, cited on 1 thread.",
    "How that work ended: 1 merged, 2 rejected, 2 reworked, 1 delivery failed, 1 delivery retried.",
  ]);
  assert.deepEqual(measured.flags, ["3 of the 4 threads it was served to had a rejected change or a failed delivery."]);
  assert.equal(measured.note, "Counts of threads.");
});

test("an unserved lesson says so, and a document without a measure shows nothing", () => {
  const empty = lessonMeasureLines({ threads: { served: 0, opened: 0, cited: 0 }, ended: {}, worthALook: [] });
  assert.deepEqual(empty.lines, ["No thread has been served this lesson yet."]);
  assert.equal(lessonMeasureLines(undefined), null);
  assert.equal(lessonMeasureLines({}), null);
});

test("work with no outcome yet is told apart from none served", () => {
  const open = lessonMeasureLines({ threads: { served: 1, servedToDeliveries: 1, opened: 0, cited: 0 }, ended: { merged: 0 } });
  assert.equal(open.lines[0], "Served to 1 thread (1 by delivery).");
  assert.equal(open.lines[2], "None of that work has a merged, rejected or failed outcome yet.");
});
