import { useRef, useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { CARD_WORDS, questionAnswerOutcome, questionAnswerPath, type QuestionCard } from "../../mcp-apps-cards.mjs";
import { markdownLinkLabels } from "../../markdown.mjs";
import { bridge } from "../bridge";
import { Actions, CardFrame, Heading, studioAction, useCardAction } from "./shared";

const MAX_QUESTION_OPTIONS = 3;

function mintOperationId() {
  return typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
    ? crypto.randomUUID()
    : `${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

async function refresh(card: QuestionCard) {
  bridge.showFollowUp(await bridge.callTool("show_question", {
    thread_id: card.threadId,
    ...(card.questionId ? { question_id: card.questionId } : {}),
  }));
}

function QuestionReply({ card, full }: { card: QuestionCard; full: boolean }) {
  const [draft, setDraft] = useState("");
  const pendingOp = useRef<{ key: string; id: string } | null>(null);
  const { run, busy, locked, exit, notice } = useCardAction(CARD_WORDS.sendingAnswer, () => CARD_WORDS.answerRecorded);

  const sendAnswer = (key: string, body: string) => run(key, async () => {
    const trimmed = body.trim();
    if (!trimmed) return { done: false, message: "", retry: true, refresh: false };
    const op = pendingOp.current?.key === key ? pendingOp.current : { key, id: mintOperationId() };
    pendingOp.current = op;
    const result = await bridge.callTool("update", {
      path: questionAnswerPath(card, op.id),
      body: trimmed,
    });
    const outcome = questionAnswerOutcome(result);
    if (outcome.done || !outcome.retry) pendingOp.current = null;
    if (outcome.done) setDraft("");
    if (outcome.done || outcome.refresh) await refresh(card);
    return outcome;
  });

  const handleSubmit = (event: FormEvent) => {
    event.preventDefault();
    if (!draft.trim() || locked) return;
    void sendAnswer("reply", draft);
  };

  const options = card.options.slice(0, MAX_QUESTION_OPTIONS);
  const canAnswer = Boolean(card.threadId && card.questionId);

  return <>
    {notice}
    {exit ? (
      <Actions actions={[studioAction(exit)]} />
    ) : canAnswer ? (
      <>
        {options.length > 0 && (
          <Actions
            max={MAX_QUESTION_OPTIONS}
            actions={options.map((option, index) => ({
              id: option.id,
              label: option.label,
              busyLabel: CARD_WORDS.sendingAnswer,
              primary: index === 0,
              busy: busy === option.id,
              disabled: locked,
              onClick: () => void sendAnswer(option.id, option.label),
            }))}
          />
        )}
        <form className="flex items-center gap-2 min-w-0" onSubmit={handleSubmit} aria-label={CARD_WORDS.sendAnswer}>
          <Input
            type="text"
            className="flex-1 min-w-0"
            value={draft}
            onChange={event => setDraft(event.target.value)}
            placeholder={CARD_WORDS.answerPlaceholder}
            aria-label={CARD_WORDS.answerPlaceholder}
            disabled={locked}
          />
          <Button
            type="submit"
            variant={options.length > 0 ? "outline" : "default"}
            className={options.length > 0 ? "mcp-apps-secondary" : "mcp-apps-primary"}
            disabled={locked || !draft.trim()}
            aria-busy={busy === "reply" || undefined}
          >
            {busy === "reply" ? CARD_WORDS.sendingAnswer : CARD_WORDS.sendAnswer}
          </Button>
        </form>
      </>
    ) : (
      !full && <Actions actions={[studioAction(card.studioUrl)]} />
    )}
  </>;
}

export function Question({ card, full }: { card: QuestionCard; full: boolean }) {
  const context = [card.projectName, card.threadTitle].filter(Boolean).join(" · ");
  const answered = Boolean(card.answer);
  const pill = answered ? CARD_WORDS.questionAnswered : CARD_WORDS.questionWaiting;

  return <CardFrame full={full} studioUrl={card.studioUrl}>
    {context && <p className="mcp-apps-muted" dir="auto">{context}</p>}
    <Heading title={markdownLinkLabels(card.question) || card.threadTitle} pill={pill} href={card.studioUrl || undefined} />
    {answered ? (
      <>
        <p className="mcp-apps-prose" dir="auto">{card.answer}</p>
        {!full && <Actions actions={[studioAction(card.studioUrl)]} />}
      </>
    ) : (
      <QuestionReply key={`${card.threadId}:${card.questionId}`} card={card} full={full} />
    )}
  </CardFrame>;
}
