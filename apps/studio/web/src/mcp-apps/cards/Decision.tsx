import { useRef } from "react";
import { MarkdownView } from "../../MarkdownView";
import { cardModel, decideOutcome, decisionContext, decisionLabel, fence, operationFor, pendingOperation, rereadOutcome, type DecideOperation, type DecisionCard, type ToolResultLike } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { Actions, CardFrame, Chip, ExpandButton, Heading, Section, studioAction, studioLabel, useCardAction, type Action } from "./shared";

/** Accept and Reject for a proposal the card may decide. A retry of the same click sends the same operation_id. A
 * decision, a conflict or a host refusal re-reads the decision and hands a readable result to `onDecided`; the
 * re-read card says what happens next. A decision also tells the model, so it stops pointing the person to Studio.
 * While a click runs, its button says so and the other one is locked; a refusal that retrying can't help leaves
 * `exit`, the Studio page to decide on instead. */
function useDecide(card: DecisionCard, onDecided?: (result: ToolResultLike) => void) {
  const { run, busy, locked, exit, notice } = useCardAction("Recording your decision…");
  const pending = useRef<DecideOperation | null>(null);
  const decide = (action: DecideOperation["action"]) => run(action, async () => {
    const { id, title, studioUrl } = card.document;
    const operation = operationFor(pending.current, action, () => crypto.randomUUID());
    const outcome = decideOutcome(await bridge.callTool("decide_proposal", { document_id: id, revision: card.revision, action, operation_id: operation.id }), studioUrl);
    if (outcome.done) void bridge.updateModelContext(`The person ${action === "accept" ? "accepted" : "rejected"} ${fence(title)} from the card.`);
    let settled = outcome;
    if (outcome.done || outcome.refresh) {
      const reread = await bridge.callTool("show_decision", { document_id: id });
      const model = cardModel("decision", reread);
      if (model.kind === "decision") onDecided?.(reread);
      if (!outcome.done) settled = rereadOutcome(outcome, model);
    }
    pending.current = pendingOperation(operation, settled);
    return settled;
  });
  const actions: Action[] = card.canDecide && !exit ? [
    { label: busy === "accept" ? "Accepting…" : "Accept", primary: true, busy: busy === "accept", disabled: locked, onClick: () => void decide("accept") },
    { label: busy === "reject" ? "Rejecting…" : "Reject", busy: busy === "reject", disabled: locked, onClick: () => void decide("reject") },
  ] : [];
  return { actions, exit, notice };
}

/** The documents this one supersedes, depends on or is constrained by, and those that point back at it. */
function Links({ card }: { card: DecisionCard }) {
  if (!card.links.length) return null;
  return <div className="mcp-apps-chips">
    {card.links.map(link => <Chip key={`${link.rel}-${link.id}`} label={link.label} title={link.title} href={link.studioUrl || undefined} />)}
  </div>;
}

/** A decision's full record: rationale, links and the document body. The record scrolls in its own column and
 * Accept and Reject sit below it, inside the safe area, so a long document never scrolls them out of reach and
 * nothing passes under them: the footer needs no surface of its own, and the host's page shows through both. */
export function DecisionDetail({ card, onDecided }: { card: DecisionCard; onDecided?: (result: ToolResultLike) => void }) {
  const { document } = card;
  const { actions, notice } = useDecide(card, onDecided);
  return <div className="mcp-apps-detail">
    <div className="mcp-apps-stack mcp-apps-detail-body">
      <div className="mcp-apps-stack-tight">
        <Heading title={document.title} pill={decisionLabel(document)} />
        {document.typeLabel && <p className="mcp-apps-muted">{document.typeLabel}</p>}
      </div>
      {document.rationale && <Section label="Why"><p className="mcp-apps-prose" dir="auto">{document.rationale}</p></Section>}
      {document.appliesTo.length > 0 && <Section label="Applies to"><p className="mcp-apps-prose" dir="auto">{document.appliesTo.join(", ")}</p></Section>}
      <Links card={card} />
      {document.body && <MarkdownView content={document.body} frontmatter={false} omitTitle={document.title} />}
    </div>
    <div className="mcp-apps-footer">
      {notice}
      <Actions actions={actions} />
    </div>
  </div>;
}

/** The inline card. Hosts allow two primary inline actions: Accept and Reject on a decidable card (its title opens
 * Studio), else Open in Studio. Expand is the host's separate fullscreen affordance, an icon at the heading's end. */
function Compact({ card }: { card: DecisionCard }) {
  const { document } = card;
  const { actions, exit, notice } = useDecide(card, bridge.showFollowUp);
  const row = exit ? [studioAction(exit)] : actions.length ? actions : [studioAction(document.studioUrl, studioLabel(document.standing))];
  return <CardFrame full={false}>
    <Heading title={document.title} pill={decisionLabel(document)} href={actions.length ? document.studioUrl || undefined : undefined}
      trailing={<ExpandButton then={() => void bridge.updateModelContext(decisionContext(document))} />} />
    {(document.typeLabel || document.rationale) && <p className="mcp-apps-prose mcp-apps-clamp-3" dir="auto">
      {document.typeLabel && <span className="mcp-apps-muted">{document.typeLabel}{document.rationale && " · "}</span>}{document.rationale}
    </p>}
    <Links card={card} />
    {notice}
    <Actions actions={row} />
  </CardFrame>;
}

export function Decision({ card, full }: { card: DecisionCard; full: boolean }) {
  if (!full) return <Compact card={card} />;
  return <CardFrame full studioUrl={card.document.studioUrl} studioLabel={studioLabel(card.document.standing, card.canDecide)}><DecisionDetail card={card} onDecided={bridge.showFollowUp} /></CardFrame>;
}
