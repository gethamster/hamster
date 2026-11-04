import { useEffect, useState } from "react";
import { ArrowLeft } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cardModel, decisionContext, type Card, type DecisionRow, type DecisionsCard } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { DecisionDetail } from "./Decision";
import { Actions, CardFrame, DecisionListRow, Empty, ErrorState, Rows, Section, Skeleton, studioAction, studioLabel, useRowLimit } from "./shared";
import { ThreadRows } from "./Thread";

const THREAD_ROWS = 5;

function groups(decisions: DecisionRow[]) {
  return [
    { label: "Awaiting a decision", rows: decisions.filter(item => item.standing === "proposed") },
    { label: "Accepted", rows: decisions.filter(item => item.standing === "accepted") },
    { label: "Earlier and reference", rows: decisions.filter(item => item.standing !== "proposed" && item.standing !== "accepted") },
  ].filter(group => group.rows.length);
}

function List({ card, rows, onOpen }: { card: DecisionsCard; rows: DecisionRow[]; onOpen?: (decision: DecisionRow) => void }) {
  if (!rows.length) return <Empty message={card.mode === "find" ? `No decisions mention "${card.query}".` : "No decisions yet. Ask to capture one from this chat."} />;
  const row = (decision: DecisionRow) => <DecisionListRow key={decision.id || decision.title} decision={decision} onOpen={onOpen} />;
  if (card.mode === "find") return <Rows>{rows.map(row)}</Rows>;
  return <>{groups(rows).map(group => <Section key={group.label} label={group.label}><Rows>{group.rows.map(row)}</Rows></Section>)}</>;
}

/** Fullscreen home: the decisions the server sent (capped, with the total), a selected decision in place, and the delivery threads. */
function DecisionsHome({ card }: { card: DecisionsCard }) {
  const [detail, setDetail] = useState<Card | null>(null);
  const [threads, setThreads] = useState<Card | null>(null);
  useEffect(() => {
    let live = true;
    void bridge.callTool("show_thread", {}).then(result => { if (live) setThreads(cardModel("threads", result)); });
    return () => { live = false; };
  }, []);
  const open = (decision: DecisionRow) => {
    setDetail({ kind: "loading" });
    void bridge.callTool("show_decision", { document_id: decision.id }).then(result => {
      const next = cardModel("decision", result);
      setDetail(next);
      if (next.kind === "decision") void bridge.updateModelContext(decisionContext(next.document));
    });
  };
  const back = () => {
    setDetail(null);
    void bridge.updateModelContext("The person is viewing the list of decisions; no decision is open.");
  };
  if (detail) return <CardFrame full studioUrl={detail.kind === "decision" ? detail.document.studioUrl : card.studioUrl} studioLabel={detail.kind === "decision" ? studioLabel(detail.document.standing) : undefined}>
    <Button variant="ghost" className="mcp-apps-back" onClick={back}><ArrowLeft />All decisions</Button>
    {detail.kind === "decision" ? <DecisionDetail card={detail} /> : detail.kind === "error" ? <ErrorState card={detail} /> : <Skeleton lines={4} />}
  </CardFrame>;
  return <CardFrame full studioUrl={card.studioUrl}>
    <List card={card} rows={card.decisions} onOpen={open} />
    {card.total > card.decisions.length && <p className="mcp-apps-muted">Showing {card.decisions.length} of {card.total}. Open Studio for the rest.</p>}
    <Section label="Delivery threads">
      {!threads || threads.kind === "loading" ? <Skeleton lines={2} />
        : threads.kind === "error" ? <ErrorState card={threads} />
        : threads.kind === "threads" && threads.threads.length ? <ThreadRows card={threads} limit={THREAD_ROWS} />
        : <Empty message="No delivery threads yet." />}
    </Section>
  </CardFrame>;
}

export function Decisions({ card, full }: { card: DecisionsCard; full: boolean }) {
  const find = card.mode === "find";
  const { limit, action } = useRowLimit(card.decisions.length, !find);
  if (full && !find) return <DecisionsHome card={card} />;
  return <CardFrame full={full} studioUrl={card.studioUrl}>
    {find && <h2 className="mcp-apps-title" dir="auto">Decisions about "{card.query}"</h2>}
    <List card={card} rows={full ? card.decisions : card.decisions.slice(0, limit)} />
    {!full && <Actions actions={[studioAction(card.studioUrl), action]} />}
  </CardFrame>;
}
