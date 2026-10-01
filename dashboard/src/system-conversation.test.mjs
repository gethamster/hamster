import test from "node:test";
import assert from "node:assert/strict";
import {
  initialConversation,
  appendExchange,
  loadConversation,
  saveConversation,
  conversationKey,
} from "./system-conversation.mjs";
const storage = (raw = null) => ({
  value: raw,
  getItem() {
    return this.value;
  },
  setItem(key, value) {
    assert.equal(key, conversationKey);
    this.value = value;
  },
});
test("one conversation returns with its exchanges and draft", () => {
  const store = storage();
  const start = initialConversation();
  const next = {
    ...appendExchange(start, "Help me prioritize"),
    draft: "Next thought",
  };
  assert.equal(start.messages.length, 0);
  assert.equal(next.messages.length, 2);
  assert.match(next.messages[1].text, /demo/i);
  assert.equal(saveConversation(store, next), true);
  assert.deepEqual(loadConversation(store).conversation, next);
});
test("malformed and future snapshots are preserved", () => {
  for (const raw of [
    "bad",
    "{}",
    JSON.stringify({ version: 2, messages: [], draft: "" }),
    JSON.stringify({
      version: 1,
      messages: [{ role: "system", text: "bad" }],
      draft: "",
    }),
  ]) {
    const store = storage(raw);
    assert.equal(loadConversation(store).blocked, true);
    assert.equal(saveConversation(store, initialConversation()), false);
    assert.equal(store.value, raw);
  }
});
test("validates input and message limits without changing prior state", () => {
  const initial = initialConversation();
  for (const text of ["", "  ", "x".repeat(4001), null])
    assert.throws(() => appendExchange(initial, text));
  assert.equal(initial.messages.length, 0);
  const full = {
    ...initial,
    messages: Array.from({ length: 500 }, (_, i) => ({
      role: i % 2 ? "assistant" : "user",
      text: "ok",
    })),
  };
  assert.throws(() => appendExchange(full, "next"), /limit/);
});
test("unavailable storage is reported and preserves session conversation", () => {
  const store = {
    getItem() {
      throw new Error("denied");
    },
    setItem() {
      throw new Error("denied");
    },
  };
  assert.equal(loadConversation(store).blocked, true);
  assert.equal(saveConversation(store, initialConversation()), false);
});
test("save catches corruption introduced after load and validates drafts", () => {
  const store = storage();
  assert.equal(loadConversation(store).blocked, false);
  store.value = "corrupt";
  assert.equal(saveConversation(store, initialConversation()), false);
  assert.equal(store.value, "corrupt");
  assert.equal(
    saveConversation(storage(), {
      ...initialConversation(),
      draft: "x".repeat(4001),
    }),
    false,
  );
});

test("serialized size cannot create a snapshot that fails to reload", () => {
  const huge = {
    ...initialConversation(),
    messages: Array.from({ length: 498 }, (_, i) => ({
      role: i % 2 ? "assistant" : "user",
      text: "\u0001".repeat(4000),
    })),
  };
  const store = storage();
  assert.equal(saveConversation(store, huge), false);
  assert.equal(store.value, null);
  assert.throws(() => appendExchange(huge, "next"), /storage limit/);
});
