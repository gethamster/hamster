import type { ReactNode } from "react";
import { BookOpen, CircleAlert, MessageCircleQuestion } from "lucide-react";
import { ListRow } from "@/components/ListRow";
import { INLINE_ROWS, type GuidanceCard, type GuidanceEntry } from "../../mcp-apps-cards.mjs";
import { markdownLinkLabels } from "../../markdown.mjs";
import { bridge } from "../bridge";
import { EmptyList } from "@/components/EmptyList";
import { Actions, CardFrame, Rows, Section, standingIcon, studioAction, useShowAll } from "./shared";

/** Guidance rows. Inline, the why is the row's one-line subtitle; fullscreen gives it a full paragraph (`why="below"`). */
function Entries({ entries, icon, why = "subtitle" }: { entries: GuidanceEntry[]; icon: ReactNode; why?: "subtitle" | "below" | "none" }) {
  return <Rows>{entries.map(entry => <div key={entry.id || entry.title}>
    <ListRow icon={icon} title={entry.title} subtitle={why === "subtitle" && entry.why || undefined} onClick={entry.studioUrl ? () => void bridge.open(entry.studioUrl) : undefined} />
    {why === "below" && entry.why && <p className="mcp-apps-entry-why" dir="auto">{entry.why}</p>}
  </div>)}</Rows>;
}

function Incomplete() {
  return <p className="mcp-apps-notice" role="status"><CircleAlert size={16} aria-hidden="true" />Guidance may be incomplete</p>;
}

/** Every section the card carries; `why` is how each guidance row shows its reason. */
function AllSections({ card, why }: { card: GuidanceCard; why: "subtitle" | "below" }) {
  return <>
    {card.decisions.length > 0 && <Section label="Must follow"><Entries entries={card.decisions} icon={standingIcon("accepted")} why={why} /></Section>}
    {card.method.length > 0 && <Section label="Method"><Entries entries={card.method} icon={<BookOpen size={16} />} why={why} /></Section>}
    {card.openProposals.length > 0 && <Section label="Open proposals"><Entries entries={card.openProposals} icon={standingIcon("proposed")} why="none" /></Section>}
    {card.openQuestions.length > 0 && <Section label="Open questions">
      <Rows>{card.openQuestions.map(question => <ListRow key={question.id} icon={<MessageCircleQuestion size={16} />} title={markdownLinkLabels(question.question)} />)}</Rows>
    </Section>}
    {card.gaps.length > 0 && <Section label="Gaps">
      <ul className="mcp-apps-list">{card.gaps.map(gap => <li key={gap} dir="auto">{gap}</li>)}</ul>
    </Section>}
  </>;
}

export function Guidance({ card, full }: { card: GuidanceCard; full: boolean }) {
  const all = useShowAll();
  const empty = !card.decisions.length && !card.method.length;
  const message = empty && <EmptyList message="No accepted decisions apply yet. Ask to capture one from this chat." />;
  if (full) return <CardFrame full studioUrl={card.studioUrl}>
    {!card.complete && <Incomplete />}
    {message}
    <AllSections card={card} why="below" />
  </CardFrame>;
  const decisions = card.decisions.slice(0, INLINE_ROWS);
  const method = card.method.slice(0, Math.max(1, INLINE_ROWS - decisions.length));
  const more = card.decisions.length + card.method.length > decisions.length + method.length || card.openProposals.length + card.openQuestions.length > 0;
  return <CardFrame full={false}>
    {!card.complete && <Incomplete />}
    {message}
    {all.inPlace ? <AllSections card={card} why="subtitle" /> : <>
      {decisions.length > 0 && <Section label="Must follow"><Entries entries={decisions} icon={standingIcon("accepted")} /></Section>}
      {method.length > 0 && <Section label="Method"><Entries entries={method} icon={<BookOpen size={16} />} /></Section>}
    </>}
    <Actions actions={[studioAction(card.studioUrl), more && all.action]} />
  </CardFrame>;
}
