import { CARD_WORDS, type IncidentCard } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { Actions, CardFrame, Heading, Section, studioAction } from "./shared";

export function Incident({ card, full }: { card: IncidentCard; full: boolean }) {
  const badge = [card.severityLabel, card.statusLabel].filter(Boolean).join(" · ");
  const meta = [card.service, card.environment].filter(Boolean).join(" · ");
  const showSummary = Boolean(card.summary && card.summary !== card.title);
  const threadAction = card.threadUrl
    ? { label: CARD_WORDS.openThread, onClick: () => void bridge.open(card.threadUrl) }
    : false;

  return <CardFrame full={full} studioUrl={card.studioUrl} studioLabel={CARD_WORDS.openIncident}>
    <Heading title={card.title} pill={badge || undefined} href={card.studioUrl || undefined} />
    {meta && <p className="mcp-apps-muted" dir="auto">{meta}</p>}
    {showSummary && <p className="mcp-apps-prose" dir="auto">{card.summary}</p>}
    {card.impact && <Section label={CARD_WORDS.impact}><p className="mcp-apps-prose" dir="auto">{card.impact}</p></Section>}
    {!full && <Actions actions={[studioAction(card.studioUrl, CARD_WORDS.openIncident), threadAction]} />}
  </CardFrame>;
}
