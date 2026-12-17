import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { ChevronRight } from "lucide-react";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { Button } from "@/components/ui/button";
import { BackButton } from "@/components/BackButton";
import { STANDING_GROUPS } from "../../knowledge.mjs";
import { CARD_WORDS, cardModel, decisionContext, decisionPage, type Card, type DecisionRow, type DecisionsCard, type ToolResultLike } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { DecisionDetail } from "./Decision";
import { EmptyList } from "@/components/EmptyList";
import { Actions, CardFrame, DecisionListRow, ErrorState, Remainder, Rows, Section, Skeleton, studioAction, studioLabel, useRowLimit } from "./shared";
import { ThreadRows } from "./Thread";

const THREAD_ROWS = 5;

/** The rows by standing, proposals first, each group headed with Studio's Knowledge list label for it. */
function groups(decisions: DecisionRow[]) {
  const order = ["proposed", "accepted", "historical", "reference"];
  return [...STANDING_GROUPS].sort(([a], [b]) => order.indexOf(a) - order.indexOf(b))
    .map(([standing, label]) => ({ standing, label, rows: decisions.filter(item => (order.includes(item.standing) ? item.standing : "reference") === standing) }))
    .filter(group => group.rows.length);
}

function rowKey(project: string, id: string) {
  return `${project}:${id}`;
}

function List({ card, rows, acceptedCount, onOpen }: { card: DecisionsCard; rows: DecisionRow[]; acceptedCount: number; onOpen?: (decision: DecisionRow) => void }) {
  const row = (decision: DecisionRow, grouped = false) => <DecisionListRow key={rowKey(decision.project, decision.id)} decision={decision} canDecide={card.mode === "find" && card.canDecide} grouped={grouped} onOpen={onOpen} />;
  if (card.mode === "find") return rows.length
    ? <Rows>{rows.map(decision => row(decision))}</Rows>
    : <EmptyList message={`No decisions mention "${card.query}".`} />;
  const waiting = rows.filter(item => item.standing === "proposed" && item.waitingOnYou);
  const listed = rows.filter(item => !waiting.includes(item));
  const waitingCapped = (card.waitingTotal ?? 0) > card.decisions.filter(row => row.waitingOnYou).length;
  const heading = !waiting.length && card.waitingComplete && !waitingCapped
    ? card.projectName ? CARD_WORDS.nothingWaiting : `${CARD_WORDS.nothingWaiting} in connected projects`
    : CARD_WORDS.waitingOnYou;
  return <>
    <div className="mcp-apps-section">
      <h2 className="mcp-apps-title">{heading}</h2>
      {card.projectName && <p className="mcp-apps-muted" dir="auto">{card.projectName}</p>}
      {!card.waitingComplete && <p className="mcp-apps-muted" role="status">{CARD_WORDS.waitingIncomplete}</p>}
      {waiting.length > 0 && <Rows>{waiting.map(decision => row(decision, true))}</Rows>}
      {waitingCapped && <Remainder shown={waiting.length} total={card.waitingTotal ?? 0} />}
    </div>
    {acceptedCount > 0 && <Collapsible className="mcp-apps-section">
      <CollapsibleTrigger render={<Button variant="ghost" size="sm" className="group justify-self-start" />}>
        <ChevronRight className="group-aria-expanded:rotate-90" aria-hidden="true" />Accepted ({acceptedCount})
      </CollapsibleTrigger>
      <CollapsibleContent><Rows>{listed.filter(item => item.standing === "accepted").map(decision => row(decision, true))}</Rows></CollapsibleContent>
    </Collapsible>}
    {groups(listed.filter(item => item.standing !== "accepted")).map(group =>
      <Section key={group.standing} label={group.label}><Rows>{group.rows.map(decision => row(decision, true))}</Rows></Section>)}
  </>;
}

function DecisionsHome({ card, paging, onBack }: { card: DecisionsCard; paging: ReactNode; onBack: () => void }) {
  const [detail, setDetail] = useState<Card | null>(null);
  const [threads, setThreads] = useState<Card | null>(null);
  useEffect(() => {
    let live = true;
    void bridge.callTool("show_thread", {}).then(result => { if (live) setThreads(cardModel("threads", result)); });
    return () => { live = false; };
  }, []);
  const show = useCallback((result: ToolResultLike) => {
    const next = cardModel("decision", result);
    setDetail(next);
    return next;
  }, []);
  const open = (decision: DecisionRow) => {
    setDetail({ kind: "loading" });
    window.scrollTo(0, 0);
    void bridge.callTool("show_decision", { document_id: decision.id, ...(decision.project && { project: decision.project }) }).then(result => {
      const next = show(result);
      if (next.kind === "decision") void bridge.updateModelContext(decisionContext(next.document));
    });
  };
  const back = () => {
    setDetail(null);
    onBack();
    void bridge.updateModelContext("The person is viewing the list of decisions; no decision is open.");
  };
  if (detail) return <CardFrame full studioUrl={detail.kind === "decision" ? detail.document.studioUrl : card.studioUrl} studioLabel={detail.kind === "decision" ? studioLabel(detail.document.standing, detail.canDecide) : undefined}>
    <div className="mcp-apps-back"><BackButton label={CARD_WORDS.allDecisions} onClick={back} flush /></div>
    {detail.kind === "decision" ? <DecisionDetail card={detail} onDecided={show} /> : detail.kind === "error" ? <ErrorState card={detail} /> : <Skeleton lines={4} />}
  </CardFrame>;
  return <CardFrame full studioUrl={card.studioUrl}>
    <List card={card} rows={card.decisions} acceptedCount={card.decisions.filter(row => row.standing === "accepted").length} onOpen={open} />
    <Remainder shown={card.decisions.length} total={card.total} />
    {paging}
    <Section label="Threads">
      {!threads || threads.kind === "loading" ? <Skeleton lines={2} />
        : threads.kind === "error" ? <ErrorState card={threads} />
        : threads.kind === "threads" && threads.threads.length ? <ThreadRows card={threads} limit={THREAD_ROWS} />
        : <EmptyList message="No threads yet. Ask for a change in this chat to start one." />}
    </Section>
  </CardFrame>;
}

export function Decisions({ card, full }: { card: DecisionsCard; full: boolean }) {
  const [pages, setPages] = useState<DecisionsCard[]>([]);
  const [fresh, setFresh] = useState<DecisionsCard | null>(null);
  const [loading, setLoading] = useState(false);
  const [showHere, setShowHere] = useState(false);
  const [stale, setStale] = useState(false);
  const [failure, setFailure] = useState<Extract<Card, { kind: "error" }> | null>(null);
  const first = fresh ?? card;
  const decisions = [...first.decisions, ...pages.flatMap(page => page.decisions)];
  const nextPath = (pages.at(-1) ?? first).nextPath;
  const displayed = { ...first, decisions };
  const find = card.mode === "find";
  const { limit, inPlace, action } = useRowLimit(Math.max(decisions.length, nextPath ? first.total : 0), !find);
  const expand = action || (!find && decisions.length > limit && {
    label: showHere ? "Show less" : "Show all", onClick: () => setShowHere(!showHere),
  });
  const expanded = full || inPlace || showHere;
  const newestRead = useRef(0);
  const load = async (restart = false) => {
    const read = ++newestRead.current;
    setLoading(true);
    if (!restart) setFailure(null);
    const path = restart ? card.refreshPath : nextPath;
    try {
      const next = decisionPage(await bridge.callTool("read", { path }));
      if (read !== newestRead.current) return;
      if (next.kind === "decisions" && restart) {
        setFresh({ ...next, projectName: card.projectName, studioUrl: card.studioUrl });
        setPages([]);
        setStale(false);
      } else if (next.kind === "decisions") {
        setPages(current => [...current, next]);
      }
      if (next.kind === "error") {
        setFailure(next);
        if (!restart && next.code === "conflict") setStale(true);
      } else if (next.kind === "cancelled") {
        setFailure({ kind: "error", code: "cancelled", message: next.message, hint: "" });
      }
      if (next.kind === "decisions") setFailure(null);
    } finally {
      if (read === newestRead.current) setLoading(false);
    }
  };
  const denied = failure && ["forbidden", "unauthorized", "not_found"].includes(failure.code);
  if (denied) return <CardFrame full={full}><ErrorState card={failure} /></CardFrame>;
  const refresh = { label: "Refresh decisions", disabled: loading, busy: loading, busyLabel: "Refreshing…", onClick: () => void load(true) };
  if (stale) return <CardFrame full={full} studioUrl={card.studioUrl}>{failure && <ErrorState card={failure} />}<Actions actions={[refresh, !full && studioAction(card.studioUrl)]} /></CardFrame>;
  const more = nextPath && {
    label: "Load more", busy: loading, disabled: loading, busyLabel: "Loading…", onClick: () => void load(),
  };
  const incomplete = !find && !first.waitingComplete;
  const recovery = failure && <ErrorState card={failure} />;
  const paging = more && <Actions actions={[more]} />;
  if (full && !find) return <DecisionsHome card={displayed} paging={<>{recovery}{incomplete && <Actions actions={[refresh]} />}{paging}</>} onBack={() => {
    setStale(true);
    void load(true);
  }} />;
  const rows = expanded ? decisions : decisions.slice(0, limit);
  const rest = !find && !expand && first.total > rows.length;
  return <CardFrame full={full} studioUrl={card.studioUrl}>
    {find && <h2 className="mcp-apps-title" dir="auto">Decisions about "{card.query}"</h2>}
    <List card={displayed} rows={rows} acceptedCount={rows.filter(row => row.standing === "accepted").length} />
    {expanded && <Remainder shown={decisions.length} total={first.total} />}
    {recovery}
    {expanded && paging}
    {!full && <Actions actions={incomplete ? [refresh, expand || studioAction(card.studioUrl)] : [studioAction(card.studioUrl, rest && card.projectName && !nextPath ? CARD_WORDS.openAll(first.total) : undefined), expand]} />}
  </CardFrame>;
}
