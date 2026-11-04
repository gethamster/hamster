import test from "node:test";
import assert from "node:assert/strict";
import { createThread, transition, decode } from "./workflow.mjs";

test("intermediate migrated v3 releases repair without discarding real user threads", () => {
  let t = createThread("Hi", "retained-user-thread");
  for (const action of ["build", "complete", "review", "release"])
    t = transition(t, action, "owner");
  const raw = JSON.stringify({
    version: 3,
    threads: [
      {
        ...t,
        records: {
          ...t.records,
          migrated: true,
          approvals: t.records.approvals.map((a) => ({
            ...a,
            approvedBy: "Historical demo participant",
          })),
        },
      },
    ],
  });
  const result = decode(raw);
  assert.equal(result[0].title, "Hi");
  assert.deepEqual(result[0].messages, t.messages);
  assert.deepEqual(result[0].records.approvals, []);
  assert.deepEqual(result[0].records.releases, []);
});
