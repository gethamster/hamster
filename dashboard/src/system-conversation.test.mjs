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

test('Chief status example preserves prior exchanges and draft, links the actual thread, and seeds once', async () => {
  const { seedCalculatorExchange } = await import('./system-conversation.mjs');
  const thread = {id:'DEMO-CALCULATOR',title:'Calculator',revision:3,lifecycle:{currentVersionId:'v3',versions:[{id:'v3',number:3,preview:{status:'preparing',checks:[]}}],release:{status:'awaiting-approval'},questions:[]}};
  const previous = {...appendExchange(initialConversation(),'Hello'),draft:'Keep my draft'};
  const seeded = seedCalculatorExchange(previous,[thread]);
  assert.deepEqual(seeded.messages.slice(0,2),previous.messages);
  assert.equal(seeded.draft,previous.draft);
  assert.match(seeded.messages.at(-1).text,/v3.*preparing/);
  assert.deepEqual(seeded.messages.at(-1).thread,{id:thread.id,title:thread.title});
  const store=storage();
  assert.equal(saveConversation(store,seeded),true);
  const restored=loadConversation(store).conversation;
  assert.deepEqual(seedCalculatorExchange(restored,[thread]),restored);
});
test('Chief status distinguishes deployment from verified success and recovery', async () => {
  const { seedCalculatorExchange } = await import('./system-conversation.mjs');
  const base={id:'DEMO-CALCULATOR',title:'Calculator',revision:2,lifecycle:{currentVersionId:'v2',versions:[{id:'v2',number:2,preview:{status:'ready',checks:[]}}],questions:[]}};
  for (const [status,expected] of [['verifying',/deployed.*smoke checks.*running/],['recovery-required',/smoke checks failed.*recovery/],['verified',/passed.*smoke checks/],['held',/held/]]) {
    const thread={...base,lifecycle:{...base.lifecycle,release:{status}}};
    assert.match(seedCalculatorExchange(initialConversation(),[thread]).messages.at(-1).text,expected);
  }
});
test('Chief does not invent missing threads and rejects malformed structured references', async () => {
  const { seedCalculatorExchange } = await import('./system-conversation.mjs');
  const initial=initialConversation();
  assert.equal(seedCalculatorExchange(initial,[]),initial);
  const messages=appendExchange(initial,'Hi').messages;
  for (const thread of [{id:'',title:'Broken'}, {id:'x',title:'x'.repeat(121)}]) {
    const value={...initial,messages:[messages[0],{...messages[1],thread}]};
    assert.equal(saveConversation(storage(),value),false);
  }
});
test('Chief includes unanswered questions inherited by a revision', async () => {
  const { seedCalculatorExchange } = await import('./system-conversation.mjs');
  const thread={id:'DEMO-CALCULATOR',title:'Calculator',members:[{id:'sam',name:'Sam'}],lifecycle:{currentVersionId:'v3',versions:[{id:'v3',number:3,preview:{status:'ready'},dependencies:{questionIds:['q1']}}],release:{status:'awaiting-approval'},questions:[{id:'q1',versionId:'v2',status:'open',assigneeId:'sam',text:'Support keyboard?'}]}};
  assert.match(seedCalculatorExchange(initialConversation(),[thread]).messages.at(-1).text,/Sam.*Support keyboard/);
});
