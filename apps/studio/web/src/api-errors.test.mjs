import test from "node:test";
import assert from "node:assert/strict";
import { NetworkError, failedReadOutcome, isAccessRefusal, isTransientError } from "./api-errors.mjs";
import { PRODUCT_NAME } from "./product-name.mjs";

test("only a dropped network, a rate limit, or a gateway timeout counts as transient", () => {
  const status = (value) => Object.assign(new Error("x"), { status: value });
  assert.equal(isTransientError(new NetworkError()), true);
  for (const value of [429, 502, 503, 504]) assert.equal(isTransientError(status(value)), true);
  for (const value of [400, 401, 403, 404, 409, 500]) assert.equal(isTransientError(status(value)), false);
  assert.equal(isTransientError(new TypeError("Failed to fetch")), false); // already mapped to NetworkError by request()
  assert.equal(isTransientError(undefined), false);
  assert.equal(new NetworkError({ cause: "c" }).cause, "c");
});

test("only 401, 403 and 404 count as an access refusal", () => {
  const status = (value) => Object.assign(new Error("x"), { status: value });
  for (const value of [401, 403, 404]) assert.equal(isAccessRefusal(status(value)), true);
  for (const value of [400, 409, 500, 502, 503]) assert.equal(isAccessRefusal(status(value)), false);
  assert.equal(isAccessRefusal(new NetworkError()), false);
  assert.equal(isAccessRefusal(undefined), false);
});

test("a failed read shows a refusal in place, stays quiet only when automatic over data, and otherwise reports", () => {
  const status = (value) => Object.assign(new Error("x"), { status: value });
  for (const value of [401, 403, 404]) for (const shown of [true, false]) for (const started of [true, false])
    assert.equal(failedReadOutcome(status(value), { shown, started }), "refused");
  for (const error of [status(500), status(503), new NetworkError()]) {
    assert.equal(failedReadOutcome(error, { shown: true, started: false }), "silent");
    assert.equal(failedReadOutcome(error, { shown: true, started: true }), "toast");
    assert.equal(failedReadOutcome(error, { shown: false, started: false }), "in-place");
    assert.equal(failedReadOutcome(error, { shown: false, started: true }), "in-place");
  }
});

test("userMessage keeps written messages and hides engine errors", async () => {
  const { userMessage } = await import("./api-errors.mjs");
  assert.equal(userMessage(new NetworkError()), `You’re offline or ${PRODUCT_NAME} can’t be reached. Check your connection, then try again.`);
  assert.equal(userMessage(new Error("Choose a project.")), "Choose a project.");
  assert.equal(userMessage(new SyntaxError("Unexpected token <"), "Try later."), "Try later.");
  assert.equal(userMessage(new TypeError("x")), `${PRODUCT_NAME} couldn’t finish that. Refresh the page.`);
  assert.equal(userMessage("text", "Fallback."), "Fallback.");
});
