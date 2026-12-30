import {
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import { ArrowLeft, ArrowRight, Check, ChevronDown, ChevronUp, ExternalLink, X } from "lucide-react";
import { cn } from "cn";
import { ApiError, apiSession, post } from "../api";
import { clearOperation, durableAction, pendingOperation, type NativeInput } from "../agent-intelligence";
import { userMessage } from "../api-errors.mjs";
import { draftKey } from "../local-drafts.mjs";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Kbd } from "@/components/ui/kbd";
import { EvidenceDisclosure } from "../components/EvidenceDisclosure";
import { isInputMethodKey } from "../components/input-method.mjs";
import { useLocalDraft } from "../components/useLocalDraft";
import { liftToastsAbove } from "../components/toast-lift";
import {
  beginInputFlight,
  endInputFlight,
  isAnswerSaved,
  noteSavedAnswer,
  SavedAnswerNote,
  SEND_SAVED_ANSWER,
} from "../IntelligenceInbox";
import {
  allowsOtherOption,
  answerForQuestion,
  initialFlowState,
  isRecommendedOption,
  isRichQuestion,
  isSetComplete,
  isTextOnlyQuestion,
  optionClickBehavior,
  reduceFlowState,
  sortRecommendedFirst,
} from "./ask-questions.mjs";

const FREEFORM_LIMIT = 16000;

export type AskQuestionsFlowProps = {
  conversationId: string;
  inputs: NativeInput[];
  heldCount?: number;
  liftToasts?: boolean;
  onReplied: () => void;
  onDismiss: () => void;
};

function clearStoredDraft(conversationId: string, inputRequestId: string) {
  try {
    const key = draftKey([apiSession()?.user.id || "anonymous", conversationId, "native-input", inputRequestId, "answer"]);
    window.localStorage.removeItem(key);
  } catch {
    // Ignore storage errors on cleanup.
  }
}

export function AskQuestionsFlow({
  conversationId,
  inputs,
  heldCount = 0,
  liftToasts = false,
  onReplied,
  onDismiss,
}: AskQuestionsFlowProps) {
  const [state, dispatch] = useReducer(reduceFlowState, inputs, initialFlowState);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState("");
  // Refused answers by question. A question that stays open shows its reason; one that somebody
  // answered elsewhere leaves with the refresh.
  const [refused, setRefused] = useState<Record<string, string>>({});
  const containerRef = useRef<HTMLDivElement>(null);
  const groupRef = useRef<HTMLDivElement>(null);
  const optionRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const otherInputRef = useRef<HTMLTextAreaElement>(null);
  const textOnlyRef = useRef<HTMLTextAreaElement>(null);
  const prevStepRef = useRef(0);
  const flowId = useId();

  useLayoutEffect(() => (liftToasts && containerRef.current ? liftToastsAbove(containerRef.current) : undefined), [liftToasts]);

  // Keep step within bounds if inputs shrink (e.g., answered elsewhere).
  const total = inputs.length;
  const safeStep = Math.min(state.step, Math.max(0, total - 1));
  const current = inputs[safeStep];

  const [currentDraft, setCurrentDraft, clearCurrentDraft] = useLocalDraft(
    [conversationId, "native-input", current?.inputRequestId || "none", "answer"],
  );

  // Sync persisted local draft or pending cached operation into flow state without marking interacted.
  const currentReqId = current?.inputRequestId || "";
  useEffect(() => {
    if (!currentReqId) return;
    const identity = `native-input:${conversationId}:${currentReqId}`;
    const cached = pendingOperation<{ inputRequestId: string; value: { optionId?: string; text?: string } }>(identity);
    if (cached?.value.value.optionId !== undefined) {
      dispatch({ type: "hydratePending", question: current, optionId: cached.value.value.optionId });
      return;
    }
    if (cached?.value.value.text !== undefined) {
      dispatch({ type: "hydratePending", question: current, text: cached.value.value.text });
      return;
    }
    if (currentDraft && (state.text[currentReqId] ?? "") !== currentDraft) {
      dispatch({ type: "hydrateDraft", question: current, value: currentDraft });
    }
  }, [conversationId, currentReqId, currentDraft]);

  // Move focus to the step's interactive control when changing steps, never on initial mount.
  useEffect(() => {
    if (prevStepRef.current === safeStep) return;
    prevStepRef.current = safeStep;
    const frame = requestAnimationFrame(() => {
      if (!current) return;
      if (isTextOnlyQuestion(current)) {
        textOnlyRef.current?.focus({ preventScroll: true });
      } else if (allowsOtherOption(current) && state.activeIndex === (current.options?.length ?? 0)) {
        otherInputRef.current?.focus({ preventScroll: true });
      } else {
        const clamped = Math.min(Math.max(0, state.activeIndex), Math.max(0, (current.options?.length ?? 1) - 1));
        const target = optionRefs.current[clamped] || groupRef.current;
        target?.focus({ preventScroll: true });
      }
    });
    return () => cancelAnimationFrame(frame);
  }, [safeStep, current]);

  // Auto-resize the inline "Something else…" field so it starts as one row and grows with content.
  const otherValue = currentReqId ? (state.text[currentReqId] ?? currentDraft) : "";
  useLayoutEffect(() => {
    const el = otherInputRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 160)}px`;
  }, [otherValue, currentReqId]);

  const options = useMemo(() => (current ? sortRecommendedFirst(current.options) : []), [current]);

  if (!current) return null;

  const textOnly = isTextOnlyQuestion(current);
  const allowsOther = allowsOtherOption(current);
  const rich = isRichQuestion(current);
  const choice = state.selected[current.inputRequestId];
  const shownError = error || refused[current.inputRequestId];
  const peekedId = state.peeked[current.inputRequestId] ?? null;
  const effectiveText = state.text[current.inputRequestId] ?? currentDraft;
  const effectiveState =
    effectiveText !== (state.text[current.inputRequestId] ?? "")
      ? { ...state, text: { ...state.text, [current.inputRequestId]: effectiveText } }
      : state;
  const currentAnswer = answerForQuestion(effectiveState, current);
  const canSubmitSet = isSetComplete(effectiveState, inputs);
  const isLastStep = safeStep >= total - 1;
  const currentIdentity = `native-input:${conversationId}:${current.inputRequestId}`;
  const currentCached = pendingOperation<{ inputRequestId: string; value: { optionId?: string; text?: string } }>(currentIdentity);
  const hasCurrentPendingRetry = Boolean(currentCached);
  const hasPendingRetry = inputs.some((q) =>
    Boolean(pendingOperation(`native-input:${conversationId}:${q.inputRequestId}`)),
  );
  // An answer the server recorded and could not send yet: a state, not a failure.
  const answerSaved =
    !submitting && inputs.some((q) => isAnswerSaved(`native-input:${conversationId}:${q.inputRequestId}`, q));
  const optionRetryId = currentCached?.value.value.optionId;
  const textRetryPending = hasCurrentPendingRetry && currentCached?.value.value.text !== undefined;
  const showSubmitButton = total > 1 ? isLastStep : rich || choice?.kind === "other" || textOnly || hasPendingRetry;
  const rowCount = options.length + (allowsOther ? 1 : 0);
  const safeActiveIndex = rowCount > 0 ? Math.min(Math.max(0, state.activeIndex), rowCount - 1) : 0;

  async function submitAnswers(overrideState = effectiveState) {
    if (submitting) return;
    const payloads: { question: NativeInput; value: { optionId?: string; text?: string } }[] = [];
    for (const q of inputs) {
      const value = answerForQuestion(overrideState, q);
      if (!value) return;
      payloads.push({ question: q, value });
    }
    setSubmitting(true);
    setError("");
    setRefused({});
    let anySentOrResolved = false;
    let failed = false;

    for (const { question, value } of payloads) {
      const identity = `native-input:${conversationId}:${question.inputRequestId}`;
      beginInputFlight(identity);
      try {
        await durableAction(
          identity,
          { inputRequestId: question.inputRequestId, value },
          (pending) =>
            post(`/api/v1/conversations/${encodeURIComponent(conversationId)}/inputs`, {
              ...pending.value,
              operationId: pending.operationId,
            }),
        );
        anySentOrResolved = true;
        if (question.inputRequestId === current.inputRequestId) clearCurrentDraft();
        clearStoredDraft(conversationId, question.inputRequestId);
      } catch (cause) {
        if (cause instanceof ApiError && cause.status === 409) {
          // Answered elsewhere (another tab or Slack), or refused while the question stays open:
          // clear local pending op, refresh, and keep going. Typed words stay for another try.
          clearOperation(identity);
          anySentOrResolved = true;
          dispatch({ type: "refused", question });
          setRefused((reasons) => ({ ...reasons, [question.inputRequestId]: userMessage(cause) }));
        } else {
          if (!noteSavedAnswer(identity, cause)) setError(userMessage(cause));
          failed = true;
          endInputFlight(identity);
          break;
        }
      }
      endInputFlight(identity);
    }

    setSubmitting(false);
    if (anySentOrResolved) onReplied();
    if (!failed && !anySentOrResolved) onReplied();
  }

  function handleOptionActivate(optionId: string, index: number) {
    if (submitting || textRetryPending || (Boolean(optionRetryId) && optionRetryId !== optionId)) return;
    const behavior = optionClickBehavior({
      state: effectiveState,
      question: current,
      optionId,
      totalQuestions: total,
    });
    const nextState = reduceFlowState(effectiveState, {
      type: "selectOption",
      question: current,
      optionId,
      index,
    });
    dispatch({ type: "selectOption", question: current, optionId, index });
    if (behavior === "submit") {
      void submitAnswers(nextState);
    } else if (behavior === "advance") {
      dispatch({ type: "setStep", step: safeStep + 1, questions: inputs });
    }
  }

  function handleAdvanceOrSubmit(overrideState = effectiveState) {
    if (submitting) return;
    if (!isLastStep) {
      if (answerForQuestion(overrideState, current)) {
        dispatch({ type: "setStep", step: safeStep + 1, questions: inputs });
      }
      return;
    }
    if (isSetComplete(overrideState, inputs)) {
      void submitAnswers(overrideState);
    }
  }

  function focusRow(index: number) {
    requestAnimationFrame(() => {
      if (allowsOther && index === options.length) {
        otherInputRef.current?.focus({ preventScroll: true });
      } else {
        optionRefs.current[index]?.focus({ preventScroll: true });
      }
    });
  }

  function handleContainerKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (isInputMethodKey(event.nativeEvent)) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onDismiss();
      return;
    }

    const target = event.target as HTMLElement | null;
    const inTextField = target?.tagName === "TEXTAREA" || target?.tagName === "INPUT";

    if (inTextField) {
      if (event.key === "Enter" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
        event.preventDefault();
        handleAdvanceOrSubmit();
        return;
      }
      if (
        !textOnly &&
        !submitting &&
        !hasCurrentPendingRetry &&
        event.key === "ArrowUp" &&
        target instanceof HTMLTextAreaElement &&
        target.selectionStart === 0 &&
        target.selectionEnd === 0 &&
        options.length > 0
      ) {
        event.preventDefault();
        const prevIndex = options.length - 1;
        dispatch({ type: "selectOption", question: current, optionId: options[prevIndex].id, index: prevIndex });
        focusRow(prevIndex);
      }
      return;
    }

    if (textOnly) return;

    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (submitting || hasCurrentPendingRetry) return;
      const delta = event.key === "ArrowDown" ? 1 : -1;
      const nextState = reduceFlowState(effectiveState, { type: "move", delta, question: current });
      dispatch({ type: "move", delta, question: current });
      focusRow(nextState.activeIndex);
      return;
    }

    if (!event.metaKey && !event.ctrlKey && !event.altKey && event.key >= "1" && event.key <= "9") {
      if (submitting) return;
      const idx = Number(event.key) - 1;
      if (idx < options.length) {
        const targetOption = options[idx];
        if (textRetryPending || (Boolean(optionRetryId) && optionRetryId !== targetOption.id)) return;
        event.preventDefault();
        focusRow(idx);
        handleOptionActivate(targetOption.id, idx);
        return;
      }
      if (allowsOther && idx === options.length) {
        if (Boolean(optionRetryId)) return;
        event.preventDefault();
        dispatch({ type: "selectOther", question: current, index: idx });
        focusRow(idx);
        return;
      }
    }

    if (event.key === "Enter" && !event.shiftKey) {
      const onRadioOrGroup =
        target?.getAttribute("role") === "radio" || target === groupRef.current;
      if (!onRadioOrGroup) return;
      // Never submit on bare Enter at mount for a single question (unless retrying a pending op).
      if (total === 1 && !effectiveState.interacted && !hasPendingRetry) return;
      event.preventDefault();
      handleAdvanceOrSubmit();
    }
  }

  const questionTitle = current.question || current.prompt;
  const headingId = `${flowId}-heading`;
  const liveAnnouncement =
    total > 1
      ? `Question ${safeStep + 1} of ${total}${heldCount > 0 ? `. ${heldCount} earlier ${heldCount === 1 ? "answer" : "answers"} already saved.` : ""}`
      : heldCount > 0
        ? `${heldCount} earlier ${heldCount === 1 ? "answer" : "answers"} already saved.`
        : "";

  return (
    <div
      ref={containerRef}
      data-slot="ask-questions-flow"
      className="flex flex-col gap-3 rounded-2xl border border-border bg-surface-control p-3 text-foreground"
      onKeyDown={handleContainerKeyDown}
    >
      <div className="sr-only" aria-live="polite" aria-atomic="true">
        {liveAnnouncement}
      </div>

      {/* Header: question line, stepper counter, non-destructive close */}
      <div className="flex items-start justify-between gap-3">
        <div className="flex min-w-0 flex-1 flex-col gap-1">
          <div className="flex items-baseline gap-2">
            <h3 id={headingId} className="m-0 text-sm font-medium leading-snug text-foreground wrap-anywhere">
              {questionTitle}
            </h3>
          </div>
          {current.details && (
            <EvidenceDisclosure label="Details">
              <p className="m-0 whitespace-pre-wrap text-xs text-muted-foreground wrap-anywhere">{current.details}</p>
            </EvidenceDisclosure>
          )}
          {!!current.links?.length && (
            <div className="flex min-w-0 flex-wrap gap-1.5 pt-0.5">
              {current.links.map((link) => (
                <Button
                  key={link.url}
                  nativeButton={false}
                  size="xs"
                  variant="ghost"
                  className="h-auto min-h-(--height-control-xs) max-w-full py-0.5 text-left whitespace-normal wrap-anywhere"
                  render={<a href={link.url} target="_blank" rel="noopener noreferrer" />}
                >
                  <ExternalLink />
                  {link.label}
                </Button>
              ))}
            </div>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          {total > 1 && (
            <span className="text-xs font-medium text-muted-foreground tabular-nums">
              {safeStep + 1} of {total}
            </span>
          )}
          <Button
            type="button"
            variant="ghost"
            size="icon-xs"
            aria-label="Close question dialog"
            title="Close (Esc)"
            onClick={onDismiss}
          >
            <X />
          </Button>
        </div>
      </div>

      {/* Body: radiogroup options (+ inline Something else row) OR multi-line textarea for text-only step */}
      {textOnly ? (
        <div className="flex flex-col gap-1.5">
          <textarea
            ref={textOnlyRef}
            rows={3}
            maxLength={FREEFORM_LIMIT}
            aria-labelledby={headingId}
            placeholder="Your answer…"
            value={effectiveText}
            disabled={submitting}
            onChange={(event) => {
              const value = event.target.value;
              setCurrentDraft(value);
              dispatch({ type: "setText", question: current, value, selectOther: false });
            }}
            className="w-full resize-y rounded-xl border border-border bg-background px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus-visible:border-stroke-hover focus-visible:outline-none"
          />
        </div>
      ) : (
        <div
          ref={groupRef}
          role="radiogroup"
          aria-labelledby={headingId}
          tabIndex={-1}
          className="flex flex-col gap-1.5 outline-none"
        >
          {options.map((option, index) => {
            const isSelected = choice?.kind === "option" && choice.optionId === option.id;
            const isActive = safeActiveIndex === index;
            const hasDescription = Boolean(option.description && option.description.trim());
            const isExpanded = hasDescription && peekedId === option.id;
            const descId = `${flowId}-desc-${option.id}`;
            const recommended = isRecommendedOption(option);

            return (
              <div
                key={option.id}
                className={cn(
                  "flex flex-col rounded-xl border transition-colors",
                  isSelected
                    ? "border-stroke-strong bg-accent/60"
                    : "border-border bg-background hover:border-stroke-hover",
                )}
              >
                <div className="flex items-start gap-2 px-2.5 py-2">
                  <button
                    ref={(el) => {
                      optionRefs.current[index] = el;
                    }}
                    type="button"
                    role="radio"
                    aria-checked={isSelected}
                    aria-describedby={isExpanded ? descId : undefined}
                    aria-keyshortcuts={index < 9 ? String(index + 1) : undefined}
                    tabIndex={isActive ? 0 : -1}
                    disabled={submitting || textRetryPending || (Boolean(optionRetryId) && optionRetryId !== option.id)}
                    onClick={() => handleOptionActivate(option.id, index)}
                    className="flex min-w-0 flex-1 items-start gap-2.5 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-md"
                  >
                    <Kbd aria-hidden="true" className="mt-0.5 shrink-0">
                      {index + 1}
                    </Kbd>
                    <span className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5 text-sm font-medium leading-snug text-foreground wrap-anywhere">
                      <span>{option.label}</span>
                      {recommended && <Badge variant="secondary">Recommended</Badge>}
                    </span>
                    {isSelected && <Check aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-foreground" />}
                  </button>
                  {hasDescription && (
                    <button
                      type="button"
                      aria-expanded={isExpanded}
                      aria-controls={descId}
                      aria-label={isExpanded ? `Hide tradeoffs for ${option.label}` : `Show tradeoffs for ${option.label}`}
                      onClick={(event) => {
                        event.stopPropagation();
                        dispatch({ type: "togglePeek", question: current, optionId: option.id });
                      }}
                      className="mt-0.5 inline-flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground hover:bg-muted hover:text-foreground"
                    >
                      {isExpanded ? <ChevronUp className="size-3.5" /> : <ChevronDown className="size-3.5" />}
                    </button>
                  )}
                </div>
                {isExpanded && (
                  <p
                    id={descId}
                    className="m-0 border-t border-border/60 px-3 py-2 pl-10 text-xs leading-relaxed text-muted-foreground wrap-anywhere"
                  >
                    {option.description}
                  </p>
                )}
              </div>
            );
          })}

          {allowsOther && (
            <div
              onClick={() => {
                if (optionRetryId) return;
                dispatch({ type: "selectOther", question: current, index: options.length });
                otherInputRef.current?.focus();
              }}
              className={cn(
                "flex items-start gap-2.5 rounded-xl border px-2.5 py-2 transition-colors cursor-text",
                choice?.kind === "other"
                  ? "border-stroke-strong bg-accent/60"
                  : "border-border bg-background hover:border-stroke-hover",
              )}
            >
              <button
                type="button"
                role="radio"
                aria-checked={choice?.kind === "other"}
                aria-label="Choose something else"
                aria-keyshortcuts={options.length < 9 ? String(options.length + 1) : undefined}
                tabIndex={-1}
                disabled={submitting || Boolean(optionRetryId)}
                onClick={(event) => {
                  event.stopPropagation();
                  if (optionRetryId) return;
                  dispatch({ type: "selectOther", question: current, index: options.length });
                  otherInputRef.current?.focus();
                }}
                className="mt-0.5 shrink-0 outline-none"
              >
                <Kbd aria-hidden="true">
                  {options.length + 1}
                </Kbd>
              </button>
              <textarea
                ref={otherInputRef}
                rows={1}
                maxLength={FREEFORM_LIMIT}
                aria-label="Something else"
                placeholder="Something else…"
                value={effectiveText}
                disabled={submitting || Boolean(optionRetryId)}
                readOnly={textRetryPending}
                onFocus={() => {
                  dispatch({ type: "selectOther", question: current, index: options.length });
                }}
                onChange={(event) => {
                  const value = event.target.value;
                  setCurrentDraft(value);
                  dispatch({ type: "setText", question: current, value, selectOther: true });
                }}
                className="min-h-5 w-full flex-1 resize-none bg-transparent text-sm leading-snug text-foreground placeholder:text-muted-foreground outline-none"
              />
              {choice?.kind === "other" && effectiveText.trim() && (
                <Check aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-foreground" />
              )}
            </div>
          )}
        </div>
      )}

      {answerSaved ? (
        <SavedAnswerNote />
      ) : (
        shownError && (
          <p role="alert" className="m-0 text-xs text-destructive">
            {shownError}
          </p>
        )
      )}

      {/* Footer: held notice / navigation / submit */}
      <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
        <div className="min-w-0 text-xs text-muted-foreground">
          {heldCount > 0 ? (
            <span role="status">
              {heldCount} earlier {heldCount === 1 ? "answer" : "answers"} already saved.
            </span>
          ) : (
            <span className="hidden sm:inline">
              {textOnly ? "Enter to continue · Esc to close" : "↑↓ move · 1–9 pick · Enter confirm · Esc close"}
            </span>
          )}
        </div>
        <div className="flex items-center gap-1.5">
          {total > 1 && safeStep > 0 && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={submitting}
              onClick={() => dispatch({ type: "setStep", step: safeStep - 1, questions: inputs })}
            >
              <ArrowLeft />
              Back
            </Button>
          )}
          {total > 1 && !isLastStep && (
            <Button
              type="button"
              size="sm"
              variant="secondary"
              disabled={submitting || !currentAnswer}
              onClick={() => dispatch({ type: "setStep", step: safeStep + 1, questions: inputs })}
            >
              Next
              <ArrowRight />
            </Button>
          )}
          {showSubmitButton && (
            <Button
              type="button"
              size="sm"
              disabled={submitting || !canSubmitSet}
              onClick={() => void submitAnswers()}
            >
              {submitting
                ? "Sending…"
                : answerSaved
                  ? SEND_SAVED_ANSWER
                  : hasPendingRetry
                    ? total > 1
                      ? "Retry answers"
                      : "Retry answer"
                    : total > 1
                      ? "Submit answers"
                      : "Submit"}
            </Button>
          )}
        </div>
      </div>
    </div>
  );
}
