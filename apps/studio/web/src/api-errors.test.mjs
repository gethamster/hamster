import test from "node:test";
import assert from "node:assert/strict";
import { NetworkError, isTransientError } from "./api-errors.mjs";

test("only a dropped network or a gateway timeout counts as transient", () => {
  const status = (value) => Object.assign(new Error("x"), { status: value });
  assert.equal(isTransientError(new NetworkError()), true);
  for (const value of [502, 503, 504]) assert.equal(isTransientError(status(value)), true);
  for (const value of [400, 401, 403, 404, 409, 500]) assert.equal(isTransientError(status(value)), false);
  assert.equal(isTransientError(new TypeError("Failed to fetch")), false); // already mapped to NetworkError by request()
  assert.equal(isTransientError(undefined), false);
  assert.equal(new NetworkError({ cause: "c" }).cause, "c");
});
