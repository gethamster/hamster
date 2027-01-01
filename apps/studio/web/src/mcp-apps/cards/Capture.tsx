import { useEffect, useState } from "react";
import { answerOutcome, answerPath, CAPTURE_WORDS, captureCard, captureStoppedContext, captureStudioUrl, elapsed, keepPolling, nextPollDelay, POLL_CEILING_MS, pollStep, refusal, type CaptureCard } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { Actions, CardFrame, Heading, studioAction, useCardAction } from "./shared";

const MAX_OPTION_BUTTONS = 3;

/** Re-reads the capture, so the card and the model context show its real state. */
async function refresh(card: CaptureCard) {
  const result = await bridge.callTool("read", { path: `discovery/${card.invocationId}` });
  const step = pollStep(result);
  if (step !== "retry") bridge.showFollowUp(result);
  if (step === "refused") void bridge.updateModelContext(captureStoppedContext(card, refusal(result, "capture").code));
  return step;
}

/** While Chief works or waits on a question (which may be answered in chat): poll at the agreed schedule,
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

/** The first open question, with its options as the card's actions. */
function Answer({ card }: { card: CaptureCard }) {
  const { run, busy, locked, exit, notice } = useCardAction("Sending your answer…");
  const request = card.requests[0];
  if (!request) return null;
  const choose = (option: string) => run(option, async () => {
    const result = await bridge.callTool("update", { path: answerPath(card, request.requestId, option) });
    const outcome = answerOutcome(result);
    if (outcome.done) bridge.showFollowUp(result);
    if (outcome.refresh) await refresh(card);
    return outcome;
  });
  const options = request.options.length <= MAX_OPTION_BUTTONS ? request.options : [];
  return <>
    <p className="mcp-apps-prose" dir="auto">{request.prompt}</p>
    {notice}
    {exit ? <Actions actions={[studioAction(exit)]} />
      : options.length
        ? <Actions max={MAX_OPTION_BUTTONS} actions={options.map((option, index) => ({ id: option.id, label: busy === option.id ? "Sending…" : option.label, primary: index === 0, busy: busy === option.id, disabled: locked, onClick: () => void choose(option.id) }))} />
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
        <p className="mcp-apps-muted">Sending it to Chief</p>
      </>;
    case "working":
      if (timedOut) return <>
        <h2 className="mcp-apps-title">Still working</h2>
        <p className="mcp-apps-muted">Open Hamster or ask again later.</p>
        <Actions actions={[studioAction(card.studioUrl)]} />
      </>;
      return <>
        <Heading title="Chief is working on it" pill={card.createdAt && elapsed(card.createdAt, now)} />
        {card.activity && <p className="mcp-apps-muted" dir="auto">{card.activity}</p>}
      </>;
    case "input_required":
      return <>
        <h2 className="mcp-apps-title">Chief has a question</h2>
        <Answer key={card.requests[0]?.requestId} card={card} />
      </>;
    case "cancelled":
      return <>
        <h2 className="mcp-apps-title">Ask cancelled</h2>
        {card.proposed?.length ? <p className="mcp-apps-muted">Documents already saved are kept.</p> : null}
        {!full && <Actions actions={[studioAction(captureStudioUrl(card))]} />}
      </>;
    // A listed document is one Studio's receipt says Chief saved. The card says only that, and that agents follow it
    // once it is accepted: the turn may also have recorded a decision on it, and a person may decide later.
    // An empty list proves only that this turn saved nothing, not that nothing waits: Chief may have found
    // an existing proposal. Chief's reply names paths and revisions, so it reaches only the model context,
    // unless nothing was saved: then it is the answer, and it says why.
    case "completed":
      if (card.proposed?.length) return <>
        <div className="mcp-apps-stack-tight">
          <h2 className="mcp-apps-title" dir="auto">{card.title || CAPTURE_WORDS.savedTitle}</h2>
          <p className="mcp-apps-muted">{CAPTURE_WORDS.saved}</p>
        </div>
        {!full && <Actions actions={[studioAction(captureStudioUrl(card))]} />}
      </>;
      if (card.proposed) return <div className="mcp-apps-stack-tight">
        <h2 className="mcp-apps-title" dir="auto">{card.title || "Capture"}</h2>
        <p className="mcp-apps-muted">{card.resultText ? CAPTURE_WORDS.savedNothing : CAPTURE_WORDS.savedNothingSilent}</p>
        {card.resultText && <p className="mcp-apps-prose" dir="auto">{card.resultText}</p>}
      </div>;
      return <>
        <div className="mcp-apps-stack-tight">
          <h2 className="mcp-apps-title" dir="auto">{card.title || "Capture finished"}</h2>
          <p className="mcp-apps-muted">Chief finished. Open Hamster to see whether it saved a document.</p>
        </div>
        {!full && <Actions actions={[studioAction(card.studioUrl)]} />}
      </>;
    // A turn that saved a document and then failed: capturing again would save it a second time.
    case "failed":
      if (card.proposed?.length) return <>
        <div className="mcp-apps-stack-tight">
          <h2 className="mcp-apps-title" dir="auto">{card.title || CAPTURE_WORDS.savedTitle}</h2>
          <p className="mcp-apps-muted">{CAPTURE_WORDS.savedThenFailed}</p>
          {card.errorMessage && <p className="mcp-apps-muted" dir="auto">{card.errorMessage}</p>}
        </div>
        {!full && <Actions actions={[studioAction(captureStudioUrl(card))]} />}
      </>;
      return <div role="alert" className="mcp-apps-stack-tight">
        <h2 className="mcp-apps-title">Capture failed</h2>
        {card.resultText && <p className="mcp-apps-prose" dir="auto">{card.resultText}</p>}
        {card.errorMessage && <p className="mcp-apps-prose" dir="auto">{card.errorMessage}</p>}
        {!card.errorTyped && <p className="mcp-apps-muted">Change the wording to capture again.</p>}
      </div>;
  }
}

export function Capture({ card, full }: { card: CaptureCard; full: boolean }) {
  // Nothing on a capture card asks for a review: Hamster shows where its document stands.
  return <CardFrame full={full} studioUrl={captureStudioUrl(card)}><Body card={card} full={full} /></CardFrame>;
}
