// Pure logic for Studio web's AskQuestionsFlow: grouping question sets,
// recommended-first option sorting, rich-question detection, and stepper state.

/**
 * A held input has already been frozen on the server (`held: true`) while waiting
 * for sibling questions in the same `inputEventId` batch.
 */
export function isHeldInput(input) {
  return Boolean(input?.held);
}

/** Whether a native input is an open question this viewer can still answer. */
export function isAnswerableQuestion(input) {
  return Boolean(
    input &&
      input.kind === "question" &&
      input.canReply &&
      (input.state === "pending" || input.state === "submitting") &&
      !isHeldInput(input),
  );
}

/** Whether a question option is marked recommended (`style === "primary"`). */
export function isRecommendedOption(option) {
  return Boolean(option && option.style === "primary");
}

/**
 * Orders options with `style === "primary"` (recommended) first, preserving
 * relative order for all other options.
 */
export function sortRecommendedFirst(options) {
  if (!Array.isArray(options) || options.length <= 1) return Array.isArray(options) ? [...options] : [];
  const primary = [];
  const rest = [];
  for (const option of options) {
    if (isRecommendedOption(option)) primary.push(option);
    else rest.push(option);
  }
  return [...primary, ...rest];
}

/** Whether any option carries a non-empty tradeoff description. */
export function isRichQuestion(question) {
  return Boolean(
    question &&
      Array.isArray(question.options) &&
      question.options.some((option) => typeof option?.description === "string" && option.description.trim().length > 0),
  );
}

/** Whether a question with options also allows a freeform "Something else..." row. */
export function allowsOtherOption(question) {
  return Boolean(
    question &&
      Array.isArray(question.options) &&
      question.options.length > 0 &&
      question.allowFreeform,
  );
}

/** Whether a question has no options and should use a multi-line text answer. */
export function isTextOnlyQuestion(question) {
  return Boolean(question && (!Array.isArray(question.options) || question.options.length === 0));
}

/**
 * Groups pending/submitting `question` inputs with `canReply` into question sets by `inputEventId`.
 *
 * The server projects `inputs` newest-first (`ORDER BY created_at DESC`), so we iterate
 * in reverse to restore oldest-set-first and question-order-within-set. An input without
 * `inputEventId` forms its own set. Held inputs (`held: true`)
 * in the same `inputEventId` are counted in `heldCount` and included in `allIds` so they
 * are not duplicated in the inbox, while excluded from `questions` (Back cannot edit a
 * stored answer).
 */
export function questionSets(inputs) {
  if (!Array.isArray(inputs) || inputs.length === 0) return [];
  const groups = new Map();
  for (let i = inputs.length - 1; i >= 0; i--) {
    const input = inputs[i];
    if (!input || input.kind !== "question" || !input.canReply) continue;
    if (input.state !== "pending" && input.state !== "submitting") continue;
    const key = input.inputEventId || input.inputRequestId || input.id;
    if (!key) continue;
    let group = groups.get(key);
    if (!group) {
      group = {
        key,
        inputEventId: input.inputEventId || null,
        questions: [],
        heldCount: 0,
        allIds: [],
      };
      groups.set(key, group);
    }
    const id = input.id || input.inputRequestId;
    if (id) group.allIds.push(id);
    if (isHeldInput(input)) {
      group.heldCount++;
    } else {
      group.questions.push(input);
    }
  }
  return [...groups.values()].filter((group) => group.questions.length > 0);
}

/**
 * Whether a question set should take over the bottom composer as `AskQuestionsFlow`.
 * A single text-only question (no options) keeps `ChiefAnswerComposer`.
 */
export function shouldUseQuestionFlow(set) {
  if (!set || !Array.isArray(set.questions) || set.questions.length === 0) return false;
  if (set.questions.length === 1 && isTextOnlyQuestion(set.questions[0])) return false;
  return true;
}

/** Number of interactive rows in an option-based question (options + optional "Something else..."). */
export function questionRowCount(question) {
  const count = Array.isArray(question?.options) ? question.options.length : 0;
  return count + (allowsOtherOption(question) ? 1 : 0);
}

/**
 * Builds the initial selection map for a set of questions: pre-selects the recommended
 * (`style === "primary"`) option where present, without marking it interacted.
 */
export function initialFlowState(questions) {
  const selected = {};
  const peeked = {};
  for (const question of questions || []) {
    const options = sortRecommendedFirst(question.options);
    const recommended = options.find(isRecommendedOption);
    if (recommended) {
      selected[question.inputRequestId] = { kind: "option", optionId: recommended.id };
      if (recommended.description?.trim()) {
        peeked[question.inputRequestId] = recommended.id;
      }
    }
  }
  return {
    step: 0,
    activeIndex: 0,
    selected,
    peeked,
    text: {},
    interacted: false,
  };
}

/**
 * Returns the answer payload `{ optionId }` or `{ text }` for a question given flow state,
 * or `null` if the question has no valid answer yet.
 */
export function answerForQuestion(state, question) {
  if (!question) return null;
  const reqId = question.inputRequestId;
  if (isTextOnlyQuestion(question)) {
    const raw = state.text[reqId] ?? "";
    return raw.trim() ? { text: raw } : null;
  }
  const choice = state.selected[reqId];
  if (!choice) return null;
  if (choice.kind === "other") {
    const raw = state.text[reqId] ?? "";
    return raw.trim() ? { text: raw } : null;
  }
  if (choice.kind === "option" && choice.optionId) {
    return { optionId: choice.optionId };
  }
  return null;
}

/** Whether every question in the set has a valid answer ready to submit. */
export function isSetComplete(state, questions) {
  if (!Array.isArray(questions) || questions.length === 0) return false;
  return questions.every((question) => answerForQuestion(state, question) !== null);
}

/**
 * Reducer for AskQuestionsFlow UI state.
 * Actions:
 * - `{ type: "reset", questions }`
 * - `{ type: "move", delta, question }`
 * - `{ type: "selectOption", question, optionId, index }`
 * - `{ type: "togglePeek", question, optionId }`
 * - `{ type: "selectOther", question, index }`
 * - `{ type: "setText", question, value, selectOther? }`
 * - `{ type: "setStep", step, questions }`
 */
export function reduceFlowState(state, action) {
  switch (action.type) {
    case "reset":
      return initialFlowState(action.questions);

    case "move": {
      const { question, delta } = action;
      const count = questionRowCount(question);
      if (count === 0) return state;
      const base = Math.min(Math.max(0, state.activeIndex), count - 1);
      const nextIndex = (base + delta + count) % count;
      const options = sortRecommendedFirst(question.options);
      const reqId = question.inputRequestId;
      if (nextIndex < options.length) {
        const option = options[nextIndex];
        return {
          ...state,
          activeIndex: nextIndex,
          interacted: true,
          selected: { ...state.selected, [reqId]: { kind: "option", optionId: option.id } },
          peeked: option.description?.trim()
            ? { ...state.peeked, [reqId]: option.id }
            : state.peeked,
        };
      }
      return {
        ...state,
        activeIndex: nextIndex,
        interacted: true,
        selected: { ...state.selected, [reqId]: { kind: "other" } },
      };
    }

    case "selectOption": {
      const { question, optionId, index } = action;
      const reqId = question.inputRequestId;
      const options = sortRecommendedFirst(question.options);
      const option = options.find((item) => item.id === optionId);
      return {
        ...state,
        activeIndex: typeof index === "number" ? index : Math.max(0, options.findIndex((item) => item.id === optionId)),
        interacted: true,
        selected: { ...state.selected, [reqId]: { kind: "option", optionId } },
        peeked: option?.description?.trim()
          ? { ...state.peeked, [reqId]: option.id }
          : state.peeked,
      };
    }

    case "refused": {
      // The answer did not count: nothing is chosen any more. Typed words stay.
      const { [action.question.inputRequestId]: _, ...selected } = state.selected;
      return { ...state, selected };
    }

    case "togglePeek": {
      const { question, optionId } = action;
      const reqId = question.inputRequestId;
      const current = state.peeked[reqId];
      return {
        ...state,
        peeked: { ...state.peeked, [reqId]: current === optionId ? null : optionId },
      };
    }

    case "selectOther": {
      const { question, index } = action;
      const reqId = question.inputRequestId;
      const options = sortRecommendedFirst(question.options);
      return {
        ...state,
        activeIndex: typeof index === "number" ? index : options.length,
        interacted: true,
        selected: { ...state.selected, [reqId]: { kind: "other" } },
      };
    }

    case "setText": {
      const { question, value, selectOther } = action;
      const reqId = question.inputRequestId;
      const nextText = { ...state.text, [reqId]: value };
      if (!selectOther) {
        return { ...state, text: nextText, interacted: true };
      }
      const options = sortRecommendedFirst(question.options);
      return {
        ...state,
        activeIndex: options.length,
        interacted: true,
        text: nextText,
        selected: { ...state.selected, [reqId]: { kind: "other" } },
      };
    }

    case "hydrateDraft": {
      const { question, value } = action;
      const reqId = question.inputRequestId;
      if ((state.text[reqId] ?? "") === value) return state;
      return { ...state, text: { ...state.text, [reqId]: value } };
    }

    case "hydratePending": {
      const { question, optionId, text } = action;
      const reqId = question.inputRequestId;
      const options = sortRecommendedFirst(question.options);
      if (optionId !== undefined) {
        const idx = Math.max(0, options.findIndex((item) => item.id === optionId));
        const option = options[idx];
        return {
          ...state,
          activeIndex: idx,
          selected: { ...state.selected, [reqId]: { kind: "option", optionId } },
          peeked: option?.description?.trim()
            ? { ...state.peeked, [reqId]: option.id }
            : state.peeked,
        };
      }
      if (text !== undefined) {
        const nextText = { ...state.text, [reqId]: text };
        if (isTextOnlyQuestion(question)) {
          return { ...state, text: nextText };
        }
        return {
          ...state,
          activeIndex: options.length,
          text: nextText,
          selected: { ...state.selected, [reqId]: { kind: "other" } },
        };
      }
      return state;
    }

    case "setStep": {
      const questions = action.questions || [];
      if (questions.length === 0) return state;
      const nextStep = Math.max(0, Math.min(action.step, questions.length - 1));
      const nextQuestion = questions[nextStep];
      const options = sortRecommendedFirst(nextQuestion.options);
      const choice = state.selected[nextQuestion.inputRequestId];
      let nextActive = 0;
      if (choice?.kind === "other") {
        nextActive = options.length;
      } else if (choice?.kind === "option") {
        const found = options.findIndex((item) => item.id === choice.optionId);
        nextActive = found >= 0 ? found : 0;
      }
      return {
        ...state,
        step: nextStep,
        activeIndex: nextActive,
      };
    }

    default:
      return state;
  }
}

/**
 * Determines what clicking an option should do:
 * - `"submit"`: immediately submit (simple single-question set, or second click on already-selected rich single question after interaction)
 * - `"advance"`: select and advance to next step (simple non-last step in multi-question set, or second click on already-selected rich non-last step)
 * - `"select"`: select and expand tradeoffs without submitting/advancing yet
 */
export function optionClickBehavior({ state, question, optionId, totalQuestions }) {
  const rich = isRichQuestion(question);
  const isSingle = totalQuestions === 1;
  const isLast = state.step >= totalQuestions - 1;
  const current = state.selected[question.inputRequestId];
  const alreadySelectedAndInteracted =
    state.interacted && current?.kind === "option" && current.optionId === optionId;

  if (!rich) {
    if (isSingle) return "submit";
    if (!isLast) return "advance";
    return "select";
  }

  if (alreadySelectedAndInteracted) {
    if (isSingle) return "submit";
    if (!isLast) return "advance";
    return "select";
  }
  return "select";
}
