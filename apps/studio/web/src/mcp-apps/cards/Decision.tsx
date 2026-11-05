import { useEffect, useId, useRef, type Ref, type RefObject } from "react";
import { StatusPill } from "@/components/StatusPill";
import { ListRow } from "@/components/ListRow";
import { MarkdownView } from "../../MarkdownView";
import { receiptSentence } from "../../knowledge.mjs";
import { briefing, cardModel, decideOutcome, decisionContext, decisionFacts, decisionLabel, fence, leadText, meaningLink, operationFor, pendingOperation, relationGroups, replacesThis, rereadApplies, rereadOnView, rereadOutcome, shortDate, type DecideOperation, type DecisionCard, type DecisionLink, type ToolResultLike } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { Actions, CardFrame, Chip, ExpandButton, Heading, Rows, Section, standingIcon, studioAction, studioLabel, useCardAction, type Action } from "./shared";

/** Reads a decision again with `show_decision`: the result, and the card model it makes. */
async function readDecision(id: string) {
  const result = await bridge.callTool("show_decision", { document_id: id });
  return { result, model: cardModel("decision", result) };
}

/** Accept and Reject for a proposal the card may decide. A retry of the same click sends the same operation_id. A
 * decision, a conflict or a host refusal re-reads the decision and hands a readable result to `onDecided`; the
 * re-read card says what happens next. A decision also tells the model, so it stops pointing the person to Studio.
 * While a click runs, its button says so and the other one is locked; a refusal that retrying can't help leaves
 * `exit`, the Studio page to decide on instead. `pending` holds the operation while a decide runs or keeps it to
 * retry, and `decides` counts the decides started, so an on-view re-read can tell that one began after it did. */
function useDecide(card: DecisionCard, onDecided?: (result: ToolResultLike) => void) {
  const { run, busy, locked, exit, notice } = useCardAction("Recording your decision…");
  const pending = useRef<DecideOperation | null>(null);
  const decides = useRef(0);
  const decide = (action: DecideOperation["action"]) => run(action, async () => {
    decides.current += 1;
    const { id, title, studioUrl } = card.document;
    const operation = operationFor(pending.current, action, () => crypto.randomUUID());
    pending.current = operation;
    const outcome = decideOutcome(await bridge.callTool("decide_proposal", { document_id: id, revision: card.revision, action, operation_id: operation.id }), studioUrl);
    if (outcome.done) void bridge.updateModelContext(`The person ${action === "accept" ? "accepted" : "rejected"} ${fence(title)} from the card.`);
    let settled = outcome;
    if (outcome.done || outcome.refresh) {
      const { result, model } = await readDecision(id);
      if (model.kind === "decision") onDecided?.(result);
      if (!outcome.done) settled = rereadOutcome(outcome, model);
    }
    pending.current = pendingOperation(operation, settled);
    return settled;
  });
  const actions: Action[] = card.canDecide && !exit ? [
    { label: busy === "accept" ? "Accepting…" : "Accept", primary: true, busy: busy === "accept", disabled: locked, onClick: () => void decide("accept") },
    { label: busy === "reject" ? "Rejecting…" : "Reject", busy: busy === "reject", disabled: locked, onClick: () => void decide("reject") },
  ] : [];
  return { actions, exit, notice, pending, decides };
}

/** An inline card re-reads its decision with `show_decision` when it scrolls back into view after being out of it
 * (not on first mount), at most once per REREAD_ON_VIEW_MS and never while a decide runs or is held, then shows what
 * it read in place: new content, or the decided state. A decide that starts before the re-read returns drops it, so
 * an older read never undoes a newer decision. It moves neither focus nor scroll, and a failed re-read keeps the card
 * as it is. */
function useRereadOnView(root: RefObject<HTMLDivElement | null>, id: string, pending: RefObject<DecideOperation | null>, decides: RefObject<number>) {
  useEffect(() => {
    const element = root.current;
    if (!element || !id) return;
    let wasOut = false;
    let last = 0;
    let live = true;
    const observer = new IntersectionObserver(entries => {
      const visible = entries.some(entry => entry.isIntersecting);
      if (!visible) { wasOut = true; return; }
      const now = Date.now();
      if (!rereadOnView({ wasOut, settling: pending.current !== null, last, now })) return;
      wasOut = false;
      last = now;
      const started = decides.current;
      void readDecision(id).then(({ result, model }) => {
        if (live && rereadApplies({ started, decides: decides.current, settling: pending.current !== null }) && model.kind === "decision") bridge.showFollowUp(result);
      });
    });
    observer.observe(element);
    return () => { live = false; observer.disconnect(); };
  }, [root, id, pending, decides]);
}

/** The relation group (`relationGroups` key) an inline count button asked fullscreen to open on. `Decision` owns it
 * across its inline and fullscreen layouts; the group's heading reads it once as it mounts, then clears it. */
type Landing = RefObject<string | null>;

/** The inline card's sentence, one muted paragraph clamped to three lines: a proposal's lead ("You decide this."),
 * the person's clause in body ink ("Sarah Chen accepted this"), then when, through which channel, their note and
 * where it applies. */
function Briefing({ card }: { card: DecisionCard }) {
  const parts = briefing(card, bridge.locale());
  if (!parts.length) return null;
  return <p className="mcp-apps-muted mcp-apps-briefing mcp-apps-clamp-3" dir="auto">
    {parts.map((part, index) => part.kind === "text" ? part.text
      : <span key={index} className={`mcp-apps-briefing-${part.kind}`}>{part.text}</span>)}
  </p>;
}

function MeaningChip({ link }: { link: DecisionLink }) {
  return <div className="mcp-apps-chips"><Chip label={link.label} title={link.title} href={link.studioUrl || undefined} /></div>;
}

/** Every relation but the one the card names, one button per kind ("Constrains 4"). Each opens fullscreen on its own
 * group; when the host doesn't go fullscreen, nothing is left to land on later. A host without fullscreen shows the
 * counts as text. */
function RelationCounts({ card, except, landing, then }: { card: DecisionCard; except: DecisionLink | null; landing: Landing; then: () => void }) {
  const groups = relationGroups(card.links, except);
  if (!groups.length) return null;
  const expands = bridge.canExpand();
  const open = (key: string) => {
    landing.current = key;
    void bridge.expand().then(() => {
      if (!bridge.isFullscreen()) landing.current = null;
      then();
    });
  };
  return <div className="mcp-apps-relations">
    {groups.map(({ key, label, links }) => expands
      ? <button key={key} type="button" className="mcp-apps-relation" title={`Open ${label} in fullscreen`} onClick={() => open(key)}>{label} {links.length}</button>
      : <span key={key} className="mcp-apps-relation">{label} {links.length}</span>)}
  </div>;
}

/** Fullscreen's labelled facts under the title: who stands behind it (or what replaced it), where it applies, and how
 * many documents it relates to, which scrolls to Relations. */
function Facts({ card, onRelated }: { card: DecisionCard; onRelated: () => void }) {
  const facts = decisionFacts(card, bridge.locale());
  if (!facts.length) return null;
  return <dl className="mcp-apps-facts">
    {facts.map(fact => <div key={fact.label} className="mcp-apps-fact">
      <dt className="mcp-apps-fact-label">{fact.label}</dt>
      <dd className="mcp-apps-fact-value">
        {fact.kind === "who" ? <span dir="auto">{fact.text}</span>
          : fact.kind === "link" ? <MeaningChip link={fact.link} />
          : fact.kind === "tags" ? <ul className="mcp-apps-tags">{fact.tags.map(tag => <li key={tag} className="mcp-apps-tag" dir="auto">{tag}</li>)}</ul>
          : <button type="button" className="mcp-apps-relation" onClick={onRelated}>{fact.count} {fact.count === 1 ? "document" : "documents"}</button>}
      </dd>
    </div>)}
  </dl>;
}

/** Each relation with its documents as rows: the linked document's standing icon, its title, and its pill. The group
 * `landing` names scrolls to the top of the record and takes focus. */
function Relations({ card, landing, ref }: { card: DecisionCard; landing?: Landing; ref: Ref<HTMLElement> }) {
  const id = useId();
  const groups = relationGroups(card.links);
  if (!groups.length) return null;
  const land = (heading: HTMLHeadingElement | null, key: string) => {
    if (!heading || !landing || landing.current !== key) return;
    landing.current = null;
    requestAnimationFrame(() => {
      heading.scrollIntoView({ block: "start" });
      heading.focus({ preventScroll: true });
    });
  };
  return <section ref={ref} className="mcp-apps-section" aria-labelledby={id} tabIndex={-1}>
    <h3 id={id} className="mcp-apps-label">Relations</h3>
    <div className="mcp-apps-stack-tight">
      {groups.map(group => <div key={group.key} className="mcp-apps-relation-group">
        <h4 ref={heading => land(heading, group.key)} tabIndex={-1} className="mcp-apps-label">{group.label}</h4>
        <Rows>{group.links.map(link => <ListRow key={`${link.rel}-${link.id}`} icon={standingIcon(link.standing)} title={link.title}
          trailing={<StatusPill>{decisionLabel(link)}</StatusPill>} onClick={() => void bridge.open(link.studioUrl)} />)}</Rows>
      </div>)}
    </div>
  </section>;
}

/** The people's decisions on the document, newest first: who, what they did in knowledge.mjs's words, when, and
 * their note. */
function Activity({ card }: { card: DecisionCard }) {
  if (!card.receipts.length) return null;
  return <Section label="Activity">
    <ol className="mcp-apps-timeline">
      {card.receipts.map(receipt => <li key={receipt.id || `${receipt.action}-${receipt.at}`}>
        <p className="mcp-apps-timeline-head"><span className="mcp-apps-timeline-actor" dir="auto">{receipt.actor}</span>
          {receipt.at && <time className="mcp-apps-muted" dateTime={receipt.at}>{shortDate(receipt.at, bridge.locale())}</time>}</p>
        <p className="mcp-apps-prose">{receiptSentence(receipt)}</p>
        {receipt.note && <blockquote className="mcp-apps-prose mcp-apps-timeline-note" dir="auto">“{receipt.note}”</blockquote>}
      </li>)}
    </ol>
  </Section>;
}

/** A decision's full record in one column: title and pill, "● For your decision" on a proposal the person decides,
 * the labelled facts (which carry the inline sentence's who, when, channel and Applies to), Why, the document body,
 * then every relation and the activity. Accept and Reject sit in the footer below the scrolling record, so a long
 * document never scrolls them out of reach. */
export function DecisionDetail({ card, onDecided, landing }: { card: DecisionCard; onDecided?: (result: ToolResultLike) => void; landing?: Landing }) {
  const { document } = card;
  const { actions, notice } = useDecide(card, onDecided);
  const relations = useRef<HTMLElement>(null);
  const decides = card.canDecide && document.standing === "proposed";
  return <div className="mcp-apps-detail">
    <div className="mcp-apps-stack mcp-apps-detail-body">
      <div className="mcp-apps-stack-tight">
        <Heading title={document.title} pill={decisionLabel(document)} />
        {document.typeLabel && <p className="mcp-apps-muted">{document.typeLabel}</p>}
        {decides && <p className="mcp-apps-for-you">For your decision</p>}
      </div>
      <Facts card={card} onRelated={() => { relations.current?.scrollIntoView({ block: "start" }); relations.current?.focus({ preventScroll: true }); }} />
      {document.rationale && <Section label="Why"><p className="mcp-apps-prose" dir="auto">{document.rationale}</p></Section>}
      {document.body && <MarkdownView content={document.body} frontmatter={false} omitTitle={document.title} />}
      <Relations card={card} landing={landing} ref={relations} />
      <Activity card={card} />
    </div>
    <div className="mcp-apps-footer">
      {notice}
      <Actions actions={actions} />
    </div>
  </div>;
}

/** The inline card reads like a briefing in three blocks: the sentence (who decides or decided it, when, where it
 * applies), then why it holds, then one button per relation kind. It names one relation in full: "Replaced by" leads
 * a superseded card; on a proposal, what it replaces or is constrained by comes between the sentence and why, as what
 * it changes; on a decided card what it replaces follows why. Hosts allow two primary inline actions: Accept and
 * Reject on a decidable card (its title opens Studio), else Open in Studio. Expand is the host's separate fullscreen
 * affordance. */
function Compact({ card, landing }: { card: DecisionCard; landing: Landing }) {
  const { document } = card;
  const { actions, exit, notice, pending, decides } = useDecide(card, bridge.showFollowUp);
  const root = useRef<HTMLDivElement>(null);
  useRereadOnView(root, document.id, pending, decides);
  const row = exit ? [studioAction(exit)] : actions.length ? actions : [studioAction(document.studioUrl, studioLabel(document.standing))];
  const context = () => void bridge.updateModelContext(decisionContext(document));
  const named = meaningLink(card);
  const lead = leadText(document);
  const why = (document.typeLabel || lead) && <p className="mcp-apps-prose mcp-apps-clamp-3" dir="auto">
    {document.typeLabel && <span className="mcp-apps-muted">{document.typeLabel}{lead && " · "}</span>}{lead}
  </p>;
  const chip = named && <MeaningChip link={named} />;
  return <CardFrame full={false} ref={root}>
    <Heading title={document.title} pill={decisionLabel(document)} href={actions.length ? document.studioUrl || undefined : undefined}
      trailing={<ExpandButton then={context} />} />
    {replacesThis(named) ? <>{chip}<Briefing card={card} />{why}</>
      : document.standing === "proposed" ? <><Briefing card={card} />{chip}{why}</>
      : <><Briefing card={card} />{why}{chip}</>}
    <RelationCounts card={card} except={named} landing={landing} then={context} />
    {notice}
    <Actions actions={row} />
  </CardFrame>;
}

export function Decision({ card, full }: { card: DecisionCard; full: boolean }) {
  const landing = useRef<string | null>(null);
  if (!full) return <Compact card={card} landing={landing} />;
  return <CardFrame full studioUrl={card.document.studioUrl} studioLabel={studioLabel(card.document.standing, card.canDecide)}>
    <DecisionDetail card={card} onDecided={bridge.showFollowUp} landing={landing} />
  </CardFrame>;
}
