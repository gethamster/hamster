import test from "node:test";
import assert from "node:assert/strict";
import { expiredDraftKey, isSessionExpired, keepExpiredDraft, takeExpiredDraft } from "./session-expiry.mjs";

const memory = () => { const data = new Map(); return { getItem: k => data.get(k) ?? null, setItem: (k, v) => data.set(k, v), removeItem: k => data.delete(k) }; };
const blocked = { getItem() { throw new Error("blocked"); }, setItem() { throw new Error("blocked"); }, removeItem() { throw new Error("blocked"); } };

test("only a 401 counts as an expired session", () => {
  assert.equal(isSessionExpired({ status: 401 }), true);
  for (const status of [400, 403, 409, 500]) assert.equal(isSessionExpired({ status }), false);
  assert.equal(isSessionExpired(undefined), false);
});

test("a kept draft comes back once, for the same user and thread only", () => {
  const storage = memory();
  assert.equal(keepExpiredDraft(storage, "u1", "t1", "hello"), true);
  assert.equal(takeExpiredDraft(storage, "u2", "t1"), "");
  assert.equal(takeExpiredDraft(storage, "u1", "t2"), "");
  assert.equal(takeExpiredDraft(storage, "u1", "t1"), "hello");
  assert.equal(takeExpiredDraft(storage, "u1", "t1"), "");
});

test("an empty draft is not kept and keys are distinct per thread", () => {
  const storage = memory();
  assert.equal(keepExpiredDraft(storage, "u1", "t1", ""), false);
  assert.notEqual(expiredDraftKey("u1", "a"), expiredDraftKey("u1", "b"));
});

test("blocked storage never throws", () => {
  assert.equal(keepExpiredDraft(blocked, "u1", "t1", "hello"), false);
  assert.equal(takeExpiredDraft(blocked, "u1", "t1"), "");
});
