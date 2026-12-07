import { useEffect, useState } from "react";
import { BackButton } from "@/components/BackButton";
import { STANDING_GROUPS } from "../../knowledge.mjs";
import { CARD_WORDS, cardModel, decisionContext, isHostRefusal, refreshedRow, type Card, type DecisionCard, type DecisionRow, type DecisionsCard, type ToolResultLike } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { DecisionDetail } from "./Decision";
import { EmptyList } from "@/components/EmptyList";
import { Actions, CardFrame, DecisionListRow, ErrorState, Rows, Section, Skeleton, studioAction, studioLabel, useRowLimit } from "./shared";
import { ThreadRows } from "./Thread";

const THREAD_ROWS = 5;

/** The rows by standing, proposals first, each group headed with Studio's Knowledge list label for it. */
function groups(decisions: DecisionRow[]) {
  const order = ["proposed", "accepted", "historical", "reference"];
  return [...STANDING_GROUPS].sort(([a], [b]) => order.indexOf(a) - order.indexOf(b))
    .map(([standing, label]) => ({ label, rows: decisions.filter(item => (order.includes(item.standing) ? item.standing : "reference") === standing) }))
    .filter(group => group.rows.length);
}

function List({ card, rows, onOpen }: { card: DecisionsCard; rows: DecisionRow[]; onOpen?: (decision: DecisionRow) => void }) {
  if (!rows.length) return <EmptyList message={card.mode === "find" ? `No decisions mention "${card.query}".` : "No decisions yet. Ask to capture one from this chat."} />;
  const row = (decision: DecisionRow, grouped = false) => <DecisionListRow key={decision.id || decision.title} decision={decision} canDecide={card.canDecide} grouped={grouped} onOpen={onOpen} />;
  if (card.mode === "find") return <Rows>{rows.map(decision => row(decision))}</Rows>;
  return <>{groups(rows).map(group => <Section key={group.label} label={group.label}><Rows>{group.rows.map(decision => row(decision, true))}</Rows></Section>)}</>;
}

/** Fullscreen home: the decisions the server sent (capped, with the total), a selected decision in place, and the threads.
 * Each decision the home reads again (on opening it, or after deciding it) updates its row, so going back shows its new standing. */
function DecisionsHome({ card }: { card: DecisionsCard }) {
  const [detail, setDetail] = useState<Card | null>(null);
  const [reread, setReread] = useState<Record<string, DecisionCard>>({});
  const [threads, setThreads] = useState<Card | null>(null);
  useEffect(() => {
    let live = true;
    void bridge.callTool("show_thread", {}).then(result => { if (live) setThreads(cardModel("threads", result)); });
    return () => { live = false; };
  }, []);
  const show = (result: ToolResultLike) => {
    const next = cardModel("decision", result);
    setDetail(next);
    if (next.kind === "decision") setReread(current => ({ ...current, [next.document.id]: next }));
    return next;
  };
  const open = (decision: DecisionRow) => {
    setDetail({ kind: "loading" });
    void bridge.callTool("show_decision", { document_id: decision.id }).then(result => {
      const next = show(result);
      if (next.kind === "decision") void bridge.updateModelContext(decisionContext(next.document));
    });
  };
  const back = () => {
    setDetail(null);
    void bridge.updateModelContext("The person is viewing the list of decisions; no decision is open.");
  };
  if (detail) return <CardFrame full studioUrl={detail.kind === "decision" ? detail.document.studioUrl : card.studioUrl} studioLabel={detail.kind === "decision" ? studioLabel(detail.document.standing, detail.canDecide) : undefined}>
    <div className="mcp-apps-back"><BackButton label={CARD_WORDS.allDecisions} onClick={back} flush /></div>
    {detail.kind === "decision" ? <DecisionDetail card={detail} onDecided={show} /> : detail.kind === "error" ? <ErrorState card={detail} /> : <Skeleton lines={4} />}
  </CardFrame>;
  return <CardFrame full studioUrl={card.studioUrl}>
    <List card={card} rows={card.decisions.map(row => refreshedRow(row, reread[row.id]))} onOpen={open} />
    <Remainder shown={card.decisions.length} total={card.total} />
    {!isHostRefusal(threads) && <Section label="Threads">
      {!threads || threads.kind === "loading" ? <Skeleton lines={2} />
        : threads.kind === "error" ? <ErrorState card={threads} />
        : threads.kind === "threads" && threads.threads.length ? <ThreadRows card={threads} limit={THREAD_ROWS} />
        : <EmptyList message="No threads yet. Ask for a change in this chat to start one." />}
    </Section>}
  </CardFrame>;
}

/** Under every row the server sent, when the team has more: where the rest are. */
function Remainder({ shown, total }: { shown: number; total: number }) {
  if (total <= shown) return null;
  return <p className="mcp-apps-muted">Showing {shown} of {total}. Open Hamster for the rest.</p>;
}

export function Decisions({ card, full }: { card: DecisionsCard; full: boolean }) {
  const find = card.mode === "find";
  const { limit, inPlace, action } = useRowLimit(card.decisions.length, !find);
  if (full && !find) return <DecisionsHome card={card} />;
  const rows = full ? card.decisions : card.decisions.slice(0, limit);
  const rest = !find && !action && card.total > rows.length;
  return <CardFrame full={full} studioUrl={card.studioUrl}>
    {find && <h2 className="mcp-apps-title" dir="auto">Decisions about "{card.query}"</h2>}
    <List card={card} rows={rows} />
    {inPlace && <Remainder shown={card.decisions.length} total={card.total} />}
    {!full && <Actions actions={[studioAction(card.studioUrl, rest ? CARD_WORDS.openAll(card.total) : undefined), action]} />}
  </CardFrame>;
}
