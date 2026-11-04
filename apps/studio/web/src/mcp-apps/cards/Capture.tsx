import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { answerOutcome, answerPath, captureCard, captureStoppedContext, elapsed, keepPolling, nextPollDelay, POLL_CEILING_MS, pollStep, refusal, type CaptureCard } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { Actions, CardFrame, Heading, studioAction } from "./shared";

const MAX_OPTION_BUTTONS = 3;

/** Re-reads the capture, so the card and the model context show its real state. */
async function refresh(card: CaptureCard) {
  const result = await bridge.callTool("read", { path: `discovery/${card.invocationId}` });
  const step = pollStep(result);
  if (step !== "retry") bridge.showFollowUp(result);
  if (step === "refused") void bridge.updateModelContext(captureStoppedContext(card, refusal(result, "capture").code));
  return step;
}

/** While Discovery works or waits on a question (which may be answered in chat): poll at the agreed schedule,
 * slower while waiting, only while visible, and stop after the limit or on a refusal. */
function usePolling(card: CaptureCard) {
  const [timedOut, setTimedOut] = useState(false);
  const [now, setNow] = useState(() => Date.now());
  const open = (card.status === "working" || card.status === "input_required") && !!card.invocationId;
  useEffect(() => {
    if (!open) return;
    const started = Date.now();
    let delay = 0;
    let timer = 0;
    let live = true;
    const clock = window.setInterval(() => setNow(Date.now()), 1000);
    const schedule = () => {
      const waiting = captureCard(bridge.getState().toolResult?.structuredContent).status === "input_required";
      delay = waiting ? POLL_CEILING_MS : nextPollDelay(delay, card.pollAfterMs);
      timer = window.setTimeout(tick, delay);
    };
    const tick = async () => {
      if (!keepPolling(Date.now() - started)) {
        setTimedOut(true);
        void bridge.updateModelContext(captureStoppedContext(card));
        return;
      }
      if (document.visibilityState !== "visible") { schedule(); return; }
      const step = await refresh(card);
      if (live && (step === "open" || step === "retry")) schedule();
    };
    const stop = () => { live = false; window.clearTimeout(timer); window.clearInterval(clock); };
    const unregister = bridge.onTeardown(stop);
    schedule();
    return () => { stop(); unregister(); };
    // One loop per invocation; a polled result keeps the loop rather than restarting it.
  }, [open, card.invocationId]);
  return { timedOut, now };
}

/** The first open question, with its options as the card's actions. Sending shows progress; a failure says why and, when it can help, lets the person try again. */
function Answer({ card }: { card: CaptureCard }) {
  const [sending, setSending] = useState(false);
  const [failure, setFailure] = useState<{ message: string; retry: boolean } | null>(null);
  const request = card.requests[0];
  if (!request) return null;
  const choose = async (option: string) => {
    setSending(true);
    setFailure(null);
    const result = await bridge.callTool("update", { path: answerPath(card, request.requestId, option) });
    const outcome = answerOutcome(result);
    setSending(false);
    if (outcome.sent) bridge.showFollowUp(result);
    else setFailure(outcome);
    if (outcome.refresh) await refresh(card);
  };
  const options = request.options.length <= MAX_OPTION_BUTTONS ? request.options : [];
  return <>
    <p className="mcp-apps-prose" dir="auto">{request.prompt}</p>
    {failure && <p className="mcp-apps-prose" role="alert">{failure.message}</p>}
    {sending && <p className="mcp-apps-muted" role="status">Sending your answer…</p>}
    {options.length
      ? <div className="mcp-apps-actions" data-actions>
        {options.map((option, index) => <Button key={option.id} variant={index === 0 ? "default" : "outline"} disabled={sending || (failure !== null && !failure.retry)} onClick={() => void choose(option.id)}>{option.label}</Button>)}
      </div>
      : <p className="mcp-apps-muted">Answer in chat.</p>}
  </>;
}

function Body({ card, full }: { card: CaptureCard; full: boolean }) {
  const { timedOut, now } = usePolling(card);
  const name = card.title ? `"${card.title}"` : "this";
  switch (card.status) {
    case "pending":
      return <>
        <h2 className="mcp-apps-title" dir="auto">Capturing {name}…</h2>
        <p className="mcp-apps-muted">Sending it to Discovery</p>
      </>;
    case "working":
      if (timedOut) return <>
        <h2 className="mcp-apps-title">Still working</h2>
        <p className="mcp-apps-muted">Open Studio or ask again later.</p>
        <Actions actions={[studioAction(card.studioUrl)]} />
      </>;
      return <>
        <Heading title="Discovery is drafting the proposal" pill={card.createdAt && elapsed(card.createdAt, now)} />
        {card.activity && <p className="mcp-apps-muted" dir="auto">{card.activity}</p>}
      </>;
    case "input_required":
      return <>
        <h2 className="mcp-apps-title">Discovery has a question</h2>
        <Answer key={card.requests[0]?.requestId} card={card} />
      </>;
    // Discovery's reply names paths and revisions; it reaches only the model context.
    case "completed":
      return <>
        <div className="mcp-apps-stack-tight">
          <h2 className="mcp-apps-title" dir="auto">{card.title || "Proposal ready for review"}</h2>
          <p className="mcp-apps-muted">Proposed, waiting for a person to review</p>
        </div>
        {!full && <Actions actions={[studioAction(card.studioUrl, "Review in Studio")]} />}
      </>;
    case "failed":
      return <div role="alert" className="mcp-apps-stack-tight">
        <h2 className="mcp-apps-title">Capture failed</h2>
        {card.errorMessage && <p className="mcp-apps-prose" dir="auto">{card.errorMessage}</p>}
        <p className="mcp-apps-muted">Change the wording to capture again.</p>
      </div>;
  }
}

export function Capture({ card, full }: { card: CaptureCard; full: boolean }) {
  return <CardFrame full={full} studioUrl={card.studioUrl} studioLabel="Review in Studio"><Body card={card} full={full} /></CardFrame>;
}
