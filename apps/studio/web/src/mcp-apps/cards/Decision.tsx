import { Button } from "@/components/ui/button";
import { MarkdownView } from "../../MarkdownView";
import { standingLabel } from "../../knowledge.mjs";
import { decisionContext, type DecisionCard } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { Actions, CardFrame, expandAction, Heading, Section, studioAction, studioLabel } from "./shared";

function Links({ card }: { card: DecisionCard }) {
  if (!card.links.length) return null;
  return <div className="mcp-apps-chips">
    {card.links.map(link => <Button key={`${link.rel}-${link.id}`} variant="secondary" size="sm" disabled={!link.studioUrl} onClick={() => void bridge.open(link.studioUrl)}>
      <span className="mcp-apps-chip-label">{link.label}</span>
      <span className="mcp-apps-chip-title" dir="auto">{link.title}</span>
    </Button>)}
  </div>;
}

/** A decision's full record: rationale, links and the document body. */
export function DecisionDetail({ card }: { card: DecisionCard }) {
  const { document } = card;
  return <div className="mcp-apps-stack">
    <div className="mcp-apps-stack-tight">
      <Heading title={document.title} pill={standingLabel(document.standing)} />
      {document.typeLabel && <p className="mcp-apps-muted">{document.typeLabel}</p>}
    </div>
    {document.rationale && <Section label="Why"><p className="mcp-apps-prose" dir="auto">{document.rationale}</p></Section>}
    {document.appliesTo.length > 0 && <Section label="Applies to"><p className="mcp-apps-prose" dir="auto">{document.appliesTo.join(", ")}</p></Section>}
    <Links card={card} />
    {document.body && <MarkdownView content={document.body} frontmatter={false} omitTitle={document.title} />}
  </div>;
}

export function Decision({ card, full }: { card: DecisionCard; full: boolean }) {
  const { document } = card;
  if (full) return <CardFrame full studioUrl={document.studioUrl} studioLabel={studioLabel(document.standing)}><DecisionDetail card={card} /></CardFrame>;
  return <CardFrame full={false}>
    <Heading title={document.title} pill={standingLabel(document.standing)} />
    {(document.typeLabel || document.rationale) && <p className="mcp-apps-prose mcp-apps-clamp-3" dir="auto">
      {document.typeLabel && <span className="mcp-apps-muted">{document.typeLabel}{document.rationale && " · "}</span>}{document.rationale}
    </p>}
    <Links card={card} />
    <Actions actions={[
      studioAction(document.studioUrl, studioLabel(document.standing)),
      expandAction("Expand", () => void bridge.updateModelContext(decisionContext(document))),
    ]} />
  </CardFrame>;
}
