import test from "node:test";
import assert from "node:assert/strict";
import {
  allowsOtherOption,
  answerForQuestion,
  initialFlowState,
  isHeldInput,
  isRichQuestion,
  isSetComplete,
  optionClickBehavior,
  questionSets,
  reduceFlowState,
  shouldUseQuestionFlow,
  sortRecommendedFirst,
} from "./ask-questions.mjs";

function makeQuestion(overrides = {}) {
  return {
    id: overrides.id ?? overrides.inputRequestId ?? "q-1",
    inputEventId: overrides.inputEventId,
    inputRequestId: overrides.inputRequestId ?? "q-1",
    kind: "question",
    prompt: "Pick one",
    question: "Pick one",
    options: [
      { id: "a", label: "Option A" },
      { id: "b", label: "Option B", style: "primary", description: "Faster and safer." },
    ],
    allowFreeform: true,
    state: "pending",
    canReply: true,
    ...overrides,
  };
}

test("questionSets groups by inputEventId oldest-first and isolates inputs without inputEventId", () => {
  // Server returns newest first (ORDER BY created_at DESC).
  const newestSingle = makeQuestion({ inputRequestId: "q-solo", inputEventId: undefined });
  const batchNewQ2 = makeQuestion({ inputRequestId: "q-new-2", inputEventId: "evt-2" });
  const batchNewQ1 = makeQuestion({ inputRequestId: "q-new-1", inputEventId: "evt-2" });
  const batchOldQ2 = makeQuestion({ inputRequestId: "q-old-2", inputEventId: "evt-1" });
  const batchOldQ1 = makeQuestion({ inputRequestId: "q-old-1", inputEventId: "evt-1" });
  const approval = { id: "ap-1", inputRequestId: "ap-1", kind: "tool-approval", state: "pending", canReply: true };
  const resolved = makeQuestion({ inputRequestId: "q-done", state: "resolved", inputEventId: "evt-0" });

  const sets = questionSets([newestSingle, batchNewQ2, batchNewQ1, approval, resolved, batchOldQ2, batchOldQ1]);
  assert.equal(sets.length, 3);
  assert.equal(sets[0].key, "evt-1");
  assert.deepEqual(sets[0].questions.map((q) => q.inputRequestId), ["q-old-1", "q-old-2"]);
  assert.equal(sets[1].key, "evt-2");
  assert.deepEqual(sets[1].questions.map((q) => q.inputRequestId), ["q-new-1", "q-new-2"]);
  assert.equal(sets[2].key, "q-solo");
  assert.deepEqual(sets[2].questions.map((q) => q.inputRequestId), ["q-solo"]);
});

test("questionSets counts held inputs and excludes them from answerable steps", () => {
  const q2 = makeQuestion({ inputRequestId: "q-2", inputEventId: "evt-1", operationId: null, held: false });
  const q1Held = makeQuestion({ inputRequestId: "q-1", inputEventId: "evt-1", operationId: "op-1", held: true });

  assert.equal(isHeldInput(q1Held), true);
  assert.equal(isHeldInput(q2), false);

  const sets = questionSets([q2, q1Held]);
  assert.equal(sets.length, 1);
  assert.equal(sets[0].heldCount, 1);
  assert.deepEqual(sets[0].questions.map((q) => q.inputRequestId), ["q-2"]);
  assert.deepEqual(sets[0].allIds, ["q-1", "q-2"]);
});

test("isHeldInput does not hide retryable post-dispatch failures with held: false", () => {
  const failedSingleQuestion = makeQuestion({
    inputRequestId: "q-failed",
    inputEventId: "evt-single",
    state: "pending",
    operationId: "op-1",
    held: false,
  });
  const failedApproval = {
    id: "ap-failed",
    inputRequestId: "ap-failed",
    kind: "tool-approval",
    state: "pending",
    operationId: "op-1",
    held: false,
    canReply: true,
  };
  const heldSibling = makeQuestion({
    inputRequestId: "q-held",
    inputEventId: "evt-batch",
    state: "pending",
    operationId: "op-1",
    held: true,
  });

  assert.equal(isHeldInput(failedSingleQuestion), false);
  assert.equal(isHeldInput(failedApproval), false);
  assert.equal(isHeldInput(heldSibling), true);

  const sets = questionSets([failedSingleQuestion]);
  assert.equal(sets.length, 1);
  assert.equal(sets[0].heldCount, 0);
  assert.deepEqual(sets[0].questions.map((q) => q.inputRequestId), ["q-failed"]);
});

test("shouldUseQuestionFlow keeps single text-only questions on ChiefAnswerComposer", () => {
  const textOnly = makeQuestion({ inputRequestId: "q-text", options: [], allowFreeform: true });
  const withOptions = makeQuestion({ inputRequestId: "q-opt" });

  assert.equal(shouldUseQuestionFlow({ questions: [textOnly] }), false);
  assert.equal(shouldUseQuestionFlow({ questions: [withOptions] }), true);
  assert.equal(shouldUseQuestionFlow({ questions: [textOnly, withOptions] }), true);
});

test("sortRecommendedFirst puts style=primary first and preserves order of others", () => {
  const sorted = sortRecommendedFirst([
    { id: "a", label: "Alpha" },
    { id: "b", label: "Beta", style: "danger" },
    { id: "c", label: "Gamma", style: "primary" },
    { id: "d", label: "Delta" },
  ]);
  assert.deepEqual(sorted.map((o) => o.id), ["c", "a", "b", "d"]);
});

test("isRichQuestion and allowsOtherOption detect descriptions and freeform flag", () => {
  const rich = makeQuestion();
  const simple = makeQuestion({
    options: [
      { id: "a", label: "A" },
      { id: "b", label: "B" },
    ],
    allowFreeform: false,
  });
  assert.equal(isRichQuestion(rich), true);
  assert.equal(isRichQuestion(simple), false);
  assert.equal(allowsOtherOption(rich), true);
  assert.equal(allowsOtherOption(simple), false);
});

test("reducer pre-selects recommended option, moves with arrows, and auto-selects Something else on typing", () => {
  const q1 = makeQuestion({ inputRequestId: "q-1" });
  const q2 = makeQuestion({
    inputRequestId: "q-2",
    options: [
      { id: "x", label: "X" },
      { id: "y", label: "Y" },
    ],
    allowFreeform: true,
  });
  const questions = [q1, q2];

  let state = initialFlowState(questions);
  assert.equal(state.interacted, false);
  assert.deepEqual(state.selected["q-1"], { kind: "option", optionId: "b" });
  assert.equal(state.peeked["q-1"], "b");
  assert.equal(isSetComplete(state, questions), false);

  // Move down from index 0 (recommended 'b') -> index 1 ('a') -> index 2 ('other').
  state = reduceFlowState(state, { type: "move", delta: 1, question: q1 });
  assert.equal(state.activeIndex, 1);
  assert.equal(state.interacted, true);
  assert.deepEqual(state.selected["q-1"], { kind: "option", optionId: "a" });

  state = reduceFlowState(state, { type: "move", delta: 1, question: q1 });
  assert.equal(state.activeIndex, 2);
  assert.deepEqual(state.selected["q-1"], { kind: "other" });
  assert.equal(answerForQuestion(state, q1), null);

  // Typing into Something else auto-selects it and produces a text answer.
  state = reduceFlowState(state, { type: "setText", question: q1, value: "Custom choice", selectOther: true });
  assert.deepEqual(answerForQuestion(state, q1), { text: "Custom choice" });

  // Advance to step 2 and pick option y.
  state = reduceFlowState(state, { type: "setStep", step: 1, questions });
  assert.equal(state.step, 1);
  state = reduceFlowState(state, { type: "selectOption", question: q2, optionId: "y", index: 1 });
  assert.deepEqual(answerForQuestion(state, q2), { optionId: "y" });
  assert.equal(isSetComplete(state, questions), true);
});

test("optionClickBehavior submits simple single questions immediately and requires confirm on rich questions", () => {
  const simple = makeQuestion({
    inputRequestId: "q-s",
    options: [
      { id: "yes", label: "Yes" },
      { id: "no", label: "No" },
    ],
  });
  const rich = makeQuestion({ inputRequestId: "q-r" });

  let state = initialFlowState([simple]);
  assert.equal(
    optionClickBehavior({ state, question: simple, optionId: "yes", totalQuestions: 1 }),
    "submit",
  );

  let richState = initialFlowState([rich]);
  // First click on pre-selected recommended option before interaction selects (does not submit yet).
  assert.equal(
    optionClickBehavior({ state: richState, question: rich, optionId: "b", totalQuestions: 1 }),
    "select",
  );
  richState = reduceFlowState(richState, { type: "selectOption", question: rich, optionId: "b", index: 0 });
  // Second click after interaction confirms and submits.
  assert.equal(
    optionClickBehavior({ state: richState, question: rich, optionId: "b", totalQuestions: 1 }),
    "submit",
  );
});

test("a refused answer is no longer chosen, and typed words stay", () => {
  const q = makeQuestion({ inputRequestId: "q-r" });
  const chosen = reduceFlowState(initialFlowState([q]), { type: "selectOption", question: q, optionId: "a" });
  assert.equal(answerForQuestion(reduceFlowState(chosen, { type: "refused", question: q }), q), null);

  const typed = reduceFlowState(chosen, { type: "setText", question: q, value: "My words" });
  const refused = reduceFlowState(typed, { type: "refused", question: q });
  assert.equal(refused.selected["q-r"], undefined);
  assert.equal(refused.text["q-r"], "My words");
});

test("hydrateDraft and hydratePending preserve interacted=false and move clamps out-of-range activeIndex", () => {
  const q = makeQuestion({ inputRequestId: "q-h" });
  let state = initialFlowState([q]);

  state = reduceFlowState(state, { type: "hydrateDraft", question: q, value: "Saved draft" });
  assert.equal(state.interacted, false);
  assert.equal(state.text["q-h"], "Saved draft");
  assert.deepEqual(state.selected["q-h"], { kind: "option", optionId: "b" });

  state = reduceFlowState(state, { type: "hydratePending", question: q, text: "Retry text" });
  assert.equal(state.interacted, false);
  assert.deepEqual(state.selected["q-h"], { kind: "other" });
  assert.deepEqual(answerForQuestion(state, q), { text: "Retry text" });

  state = reduceFlowState(state, { type: "hydratePending", question: q, optionId: "a" });
  assert.equal(state.interacted, false);
  assert.deepEqual(state.selected["q-h"], { kind: "option", optionId: "a" });
  assert.equal(state.activeIndex, 1);

  // Moving when activeIndex is out of range (e.g. after inputs shrank) clamps cleanly.
  const smaller = makeQuestion({
    inputRequestId: "q-small",
    options: [
      { id: "x", label: "X" },
      { id: "y", label: "Y" },
    ],
    allowFreeform: false,
  });
  const moved = reduceFlowState({ ...state, activeIndex: 5 }, { type: "move", delta: 1, question: smaller });
  assert.equal(moved.activeIndex, 0);
});
