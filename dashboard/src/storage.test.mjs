import test from "node:test";
import assert from "node:assert/strict";
import {
  loadWorkspace,
  saveWorkspace,
  storageKey,
  backupKey,
} from "./storage.mjs";
import { createThread, transition, decode } from "./workflow.mjs";
const fake = (raw) => {
  const data = new Map(raw === null ? [] : [[storageKey, raw]]);
  return {
    getItem: (k) => data.get(k) ?? null,
    setItem: (k, v) => data.set(k, v),
  };
};
test("unreadable storage is preserved and autosave remains blocked", () => {
  const storage = fake("{partial-user-data");
  const result = loadWorkspace(storage, () => [createThread("Seed", "seed")]);
  assert.equal(result.blocked, true);
  assert.deepEqual(result.items, []);
  assert.equal(
    saveWorkspace(
      storage,
      [createThread("Replacement", "bad")],
      result.blocked,
    ),
    false,
  );
  assert.equal(storage.getItem(storageKey), "{partial-user-data");
  assert.equal(storage.getItem(backupKey), "{partial-user-data");
});
test("all legacy phases preserve user threads and exact raw backup", () => {
  for (const phase of [
    "discovery",
    "building",
    "prototype",
    "review",
    "released",
  ]) {
    let t = createThread("Hi", "user-owned");
    for (const action of ["build", "complete", "review", "release"]) {
      if (t.phase === phase) break;
      t = transition(t, action, "owner");
    }
    const { records: _records, previewKind: _previewKind, ...legacy } = t;
    const raw = JSON.stringify({ version: 2, threads: [legacy] });
    const storage = fake(raw);
    const result = loadWorkspace(storage, () => []);
    assert.equal(result.blocked, false);
    assert.deepEqual(
      result.items.find((t) => t.id === legacy.id).messages,
      legacy.messages,
    );
    assert.equal(storage.getItem(backupKey), raw);
    assert.equal(storage.getItem(storageKey), raw);
  }
});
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

test("saving rechecks existing raw data and never overwrites a damaged concurrent value", () => {
  const storage = fake("{external-damaged-data");
  assert.equal(
    saveWorkspace(storage, [createThread("Working draft", "draft")], false),
    false,
  );
  assert.equal(storage.getItem(storageKey), "{external-damaged-data");
  assert.equal(storage.getItem(backupKey), "{external-damaged-data");
});
