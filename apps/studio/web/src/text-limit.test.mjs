import test from "node:test";
import assert from "node:assert/strict";
import { TEXT_LIMIT_BYTES, withinTextLimit } from "./text-limit.mjs";

test("the text limit counts UTF-8 bytes and includes the limit itself", () => {
  assert.equal(TEXT_LIMIT_BYTES, 4000);
  assert.equal(withinTextLimit("a".repeat(4000)), true);
  assert.equal(withinTextLimit("a".repeat(4001)), false);
  assert.equal(withinTextLimit("決".repeat(1333)), true); // 3,999 bytes
  assert.equal(withinTextLimit("決".repeat(1334)), false); // 4,002 bytes, 1,334 characters
});
