import { useEffect, useSyncExternalStore } from "react";
import { CARD_WORDS, cancelledCaptureContext, captureContext, captureStudioUrl, cardKind, cardModel, isFullLayout, type Card } from "../mcp-apps-cards.mjs";
import { bridge } from "./bridge";
import { Capture } from "./cards/Capture";
import { Decision } from "./cards/Decision";
import { Decisions } from "./cards/Decisions";
import { Guidance } from "./cards/Guidance";
import { Incident } from "./cards/Incident";
import { Message } from "./cards/Message";
import { Question } from "./cards/Question";
import { Actions, CardFrame, ErrorState, Skeleton, studioAction } from "./cards/shared";
import { EmptyList } from "@/components/EmptyList";
import { Source } from "./cards/Source";
import { Thread, Threads } from "./cards/Thread";

function mainStudioUrl(card: Card): string {
  if (card.kind === "decision") return card.document.studioUrl;
  if (card.kind === "capture") return captureStudioUrl(card);
  return "studioUrl" in card ? card.studioUrl : "";
}

/** `kind` is the card the view is loading, so its skeleton takes that card's shape. */
function Content({ card, kind, full, toolResultVersion }: { card: Card; kind: string; full: boolean; toolResultVersion: number }) {
  switch (card.kind) {
    case "decisions": return <Decisions key={toolResultVersion} card={card} full={full} />;
    case "decision": return <Decision card={card} full={full} />;
    case "capture": return <Capture card={card} full={full} />;
    case "message": return <Message card={card} full={full} />;
    case "thread": return <Thread card={card} full={full} />;
    case "threads": return <Threads card={card} full={full} />;
    case "guidance": return <Guidance card={card} full={full} />;
    case "source": return <Source card={card} full={full} />;
    case "question": return <Question card={card} full={full} />;
    case "incident": return <Incident card={card} full={full} />;
    case "error": return <CardFrame full={full}><ErrorState card={card} /></CardFrame>;
    case "cancelled": return <CardFrame full={full} studioUrl={card.studioUrl}><EmptyList message={card.message} />{!full && <Actions actions={[studioAction(card.studioUrl)]} />}</CardFrame>;
    case "loading": return <CardFrame full={full}>
      <p className="sr-only" role="status">{CARD_WORDS.loading}</p>
      {kind === "decision" && !full ? <Skeleton shape="decision" /> : <Skeleton lines={full ? 4 : 2} />}
    </CardFrame>;
  }
}

/** Picks the card from the result's declared kind, else the tool that opened the view, and lays it out for the host's display mode. */
export function View() {
  const state = useSyncExternalStore(bridge.subscribe, bridge.getState);
  const tool = bridge.toolName();
  const kind = cardKind(state.toolResult, tool);
  const card: Card = state.disconnected && !state.toolResult
    ? { kind: "error", code: "disconnected", message: "This card couldn't connect. Reload the conversation to try again.", hint: "" }
    : cardModel(kind, state.toolResult, state.toolInput ?? undefined);
  const status = state.toolResult ? "ready" : card.kind === "error" ? "failed" : "loading";
  const studioUrl = mainStudioUrl(card);
  const context = card.kind === "capture" ? captureContext(card)
    : card.kind === "cancelled" && card.title !== undefined ? cancelledCaptureContext(card) : null;

  useEffect(() => { document.body.dataset.status = status; }, [status]);
  useEffect(() => { bridge.setOpenInAppUrl(studioUrl); }, [studioUrl]);
  useEffect(() => { if (context !== null) void bridge.updateModelContext(context); }, [context]);

  return <Content card={card} kind={kind} toolResultVersion={state.toolResultVersion} full={isFullLayout(state.hostContext, state.entrypoint, bridge.isChatGPT())} />;
}
