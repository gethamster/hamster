import test from "node:test";
import assert from "node:assert/strict";
import { shouldSubmitOnEnter } from "./composer-keyboard.mjs";

test("Enter sends text, while Shift+Enter and IME composition keep editing", () => {
  const enter = {
    key: "Enter",
    defaultPrevented: false,
    shiftKey: false,
    isComposing: false,
  };
  assert.equal(shouldSubmitOnEnter(enter, "Hello"), true);
  assert.equal(
    shouldSubmitOnEnter({ ...enter, shiftKey: true }, "Hello"),
    false,
  );
  assert.equal(
    shouldSubmitOnEnter({ ...enter, isComposing: true }, "Hello"),
    false,
  );
  assert.equal(
    shouldSubmitOnEnter({ ...enter, keyCode: 229 }, "Hello"),
    false,
  );
  assert.equal(
    shouldSubmitOnEnter({ ...enter, key: "ArrowDown" }, "Hello"),
    false,
  );
  assert.equal(shouldSubmitOnEnter(enter, "   "), false);
});

test("mention handlers can consume Enter without sending the message", () => {
  assert.equal(
    shouldSubmitOnEnter({ key: "Enter", defaultPrevented: true }, "Hi @Sam"),
    false,
  );
});
