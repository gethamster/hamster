import { useEffect, useSyncExternalStore } from "react";
import { captureContext, cardKind, cardModel, isFullLayout, type Card } from "../mcp-apps-cards.mjs";
import { bridge } from "./bridge";
import { Capture } from "./cards/Capture";
import { Decision } from "./cards/Decision";
import { Decisions } from "./cards/Decisions";
import { Guidance } from "./cards/Guidance";
import { Actions, CardFrame, Empty, ErrorState, Skeleton, studioAction } from "./cards/shared";
import { Thread, Threads } from "./cards/Thread";

function mainStudioUrl(card: Card): string {
  if (card.kind === "decision") return card.document.studioUrl;
  return "studioUrl" in card ? card.studioUrl : "";
}

function Content({ card, full }: { card: Card; full: boolean }) {
  switch (card.kind) {
    case "decisions": return <Decisions card={card} full={full} />;
    case "decision": return <Decision card={card} full={full} />;
    case "capture": return <Capture card={card} full={full} />;
    case "thread": return <Thread card={card} full={full} />;
    case "threads": return <Threads card={card} full={full} />;
    case "guidance": return <Guidance card={card} full={full} />;
    case "error": return <CardFrame full={full}><ErrorState card={card} /></CardFrame>;
    case "cancelled": return <CardFrame full={full} studioUrl={card.studioUrl}><Empty message={card.message} />{!full && <Actions actions={[studioAction(card.studioUrl)]} />}</CardFrame>;
    case "loading": return <CardFrame full={full}><Skeleton lines={full ? 4 : 2} /></CardFrame>;
  }
}

/** Picks the card from the result's declared kind, else the tool that opened the view, and lays it out for the host's display mode. */
export function View() {
  const state = useSyncExternalStore(bridge.subscribe, bridge.getState);
  const tool = bridge.toolName();
  const card: Card = state.disconnected && !state.toolResult
    ? { kind: "error", code: "disconnected", message: "This card couldn't connect. Reload the conversation to try again.", hint: "" }
    : cardModel(cardKind(state.toolResult, tool), state.toolResult, state.toolInput ?? undefined);
  const status = state.toolResult ? "ready" : card.kind === "error" ? "failed" : "loading";
  const studioUrl = mainStudioUrl(card);
  const context = card.kind === "capture" ? captureContext(card) : null;

  useEffect(() => { document.body.dataset.status = status; }, [status]);
  useEffect(() => { bridge.setOpenInAppUrl(studioUrl); }, [studioUrl]);
  useEffect(() => { if (context !== null) void bridge.updateModelContext(context); }, [context]);

  return <Content card={card} full={isFullLayout(state.hostContext, state.entrypoint, bridge.isChatGPT())} />;
}
