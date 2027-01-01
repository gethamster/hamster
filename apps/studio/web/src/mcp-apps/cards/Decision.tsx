import { useEffect, useId, useRef, type RefObject } from "react";
import { StatusPill } from "@/components/StatusPill";
import { ListRow } from "@/components/ListRow";
import { PersonAvatar } from "@/components/PersonAvatar";
import { MarkdownView } from "../../MarkdownView";
import { receiptSentence } from "../../knowledge.mjs";
import { shortDate } from "../../reader-dates.mjs";
import { CARD_WORDS, cardModel, decideOutcome, decisionContext, decisionFacts, decisionLabel, decisionNote, fence, inlineChips, operationFor, pendingOperation, relationGroups, rereadApplies, rereadOnView, rereadOutcome, type DecideOperation, type DecisionCard, type PersonChip as Person, type ToolResultLike } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { Actions, CardFrame, Chip, ExpandButton, Heading, Rows, Section, standingIcon, studioAction, studioLabel, useCardAction, type Action } from "./shared";

/** Reads a decision again with `show_decision`: the result, and the card model it makes. */
async function readDecision(id: string, project = "") {
  const result = await bridge.callTool("show_decision", { document_id: id, ...(project && { project }) });
  return { result, model: cardModel("decision", result) };
}

/** Accept and Reject for a proposal the card may decide. A retry of the same click sends the same operation_id. A
 * decision, a conflict or a host refusal re-reads the decision and hands a readable result to `onDecided`; the
 * re-read card says what happens next. A decision also tells the model, so it stops pointing the person to Studio.
 * While a click runs, its button and a screen reader say so and the other one is locked; once it lands a screen
 * reader hears the outcome. A refusal that retrying can't help leaves `exit`, the Studio page to decide on instead.
 * `pending` holds the operation while a decide runs or keeps it to retry, and `decides` counts the decides started,
 * so an on-view re-read can tell that one began after it did. */
function useDecide(card: DecisionCard, onDecided?: (result: ToolResultLike) => void) {
  const { run, busy, locked, exit, notice } = useCardAction(key => CARD_WORDS.deciding[key as DecideOperation["action"]], key => CARD_WORDS.decided[key as DecideOperation["action"]]);
  const pending = useRef<DecideOperation | null>(null);
  const decides = useRef(0);
  const decide = (action: DecideOperation["action"]) => run(action, async () => {
    decides.current += 1;
    const { id, title, studioUrl } = card.document;
    const { project } = card;
    const operation = operationFor(pending.current, action, () => crypto.randomUUID());
    pending.current = operation;
    const outcome = decideOutcome(await bridge.callTool("decide_proposal", { document_id: id, revision: card.revision, action, operation_id: operation.id, ...(project && { project }) }), studioUrl);
    if (outcome.done) void bridge.updateModelContext(`The person ${action === "accept" ? "accepted" : "rejected"} ${fence(title)} from the card.`);
    let settled = outcome;
    if (outcome.done || outcome.refresh) {
      const { result, model } = await readDecision(id, project);
      if (model.kind === "decision") onDecided?.(result);
      if (!outcome.done) settled = rereadOutcome(outcome, model);
    }
    pending.current = pendingOperation(operation, settled);
    return settled;
  });
  const actions: Action[] = card.canDecide && !exit ? [
    { label: "Accept", busyLabel: CARD_WORDS.deciding.accept, primary: true, busy: busy === "accept", disabled: locked, onClick: () => void decide("accept") },
    { label: "Reject", busyLabel: CARD_WORDS.deciding.reject, busy: busy === "reject", disabled: locked, onClick: () => void decide("reject") },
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

/** Whether fullscreen should open at Links: an inline relation chip that folds in more relations asked for it.
 * `Decision` owns it across its inline and fullscreen layouts; the record reads it once as it mounts, then clears it. */
type Landing = RefObject<boolean>;

/** Who stands behind the document, as a byline: Studio's initials avatar, the name as Studio sets a person's name
 * (body ink, medium) and the muted date, "Jordan Kim · Nov 5",
 * read aloud as "Proposed by Jordan Kim, Nov 5". Not interactive. */
function Byline({ person }: { person: Person }) {
  return <p className="mcp-apps-byline">
    <PersonAvatar name={person.actor} className="mcp-apps-avatar" />
    <span className="sr-only">{CARD_WORDS.personName(person.verb, person.actor, person.date)}</span>
    <span aria-hidden="true">
      <span className="mcp-apps-byline-name" dir="auto">{person.actor}</span>
      {person.date && <span className="mcp-apps-nowrap"> · {person.date}</span>}
    </span>
  </p>;
}

/** The inline chip row: the one relation that carries the meaning (on a superseded card, what superseded it). It
 * links its document; when the document has more relations it ends in "+N" and opens fullscreen at Links instead
 * (or Studio, on a host without fullscreen). */
function ChipRow({ card, landing, then }: { card: DecisionCard; landing: Landing; then: () => void }) {
  const { link, more } = inlineChips(card, bridge.locale());
  if (!link) return null;
  const open = () => {
    if (!bridge.canExpand()) return void bridge.open(card.document.studioUrl);
    landing.current = true;
    void bridge.expand().then(() => {
      if (!bridge.isFullscreen()) landing.current = false;
      then();
    });
  };
  return <div className="mcp-apps-chips">
    {more
      ? <Chip label={link.label} title={link.title} more={CARD_WORDS.more(more)} name={`${link.label} ${link.title}, ${CARD_WORDS.moreName(more)}`} onClick={open} />
      : <Chip label={link.label} title={link.title} href={link.studioUrl || undefined} />}
  </div>;
}

/** Fullscreen's labelled facts under the title: who stands behind it (or what superseded it), and where it applies. */
function Facts({ card }: { card: DecisionCard }) {
  const facts = decisionFacts(card, bridge.locale());
  if (!facts.length) return null;
  return <dl className="mcp-apps-facts">
    {facts.map(fact => <div key={fact.label} className="mcp-apps-fact">
      <dt className="mcp-apps-fact-label">{fact.label}</dt>
      <dd className="mcp-apps-fact-value">
        {fact.kind === "person" ? <div className="mcp-apps-fact-person"><Byline person={fact.person} />{fact.person.channel && <span className="mcp-apps-muted">{fact.person.channel}</span>}</div>
          : fact.kind === "link" ? <div className="mcp-apps-chips"><Chip label={fact.link.label} title={fact.link.title} href={fact.link.studioUrl || undefined} /></div>
          : <ul className="mcp-apps-tags">{fact.tags.map(tag => <li key={tag} className="mcp-apps-tag" dir="auto">{tag}</li>)}</ul>}
      </dd>
    </div>)}
  </dl>;
}

/** Each relation with its documents as rows: the linked document's standing icon, its title, and its pill. */
function Relations({ card, ref }: { card: DecisionCard; ref: RefObject<HTMLElement | null> }) {
  const id = useId();
  const groups = relationGroups(card.links);
  if (!groups.length) return null;
  return <section ref={ref} className="mcp-apps-section" aria-labelledby={id} tabIndex={-1}>
    <h3 id={id} className="mcp-apps-label">{CARD_WORDS.relations}</h3>
    <div className="mcp-apps-stack-tight">
      {groups.map(group => <div key={group.key} className="mcp-apps-relation-group">
        <h4 className="mcp-apps-label">{group.label}</h4>
        <Rows>{group.links.map(link => <ListRow key={`${link.rel}-${link.id}`} icon={standingIcon(link.standing)} title={link.title}
          trailing={<StatusPill>{decisionLabel(link)}</StatusPill>} onClick={() => void bridge.open(link.studioUrl)} />)}</Rows>
      </div>)}
    </div>
  </section>;
}

/** The people's decisions on the document, newest first, as Studio's Activity list shows them: the person (with their
 * initials avatar), what they did in Studio's words, when, and their note. */
function Activity({ card }: { card: DecisionCard }) {
  if (!card.receipts.length) return null;
  return <Section label={CARD_WORDS.activity}>
    <ol className="document-activity">
      {card.receipts.map(receipt => <li key={receipt.id || `${receipt.action}-${receipt.at}`}>
        <PersonAvatar name={receipt.actor} className="mcp-apps-avatar" />
        <div>
          <strong dir="auto">{receipt.actor}</strong>
          <span>{receiptSentence(receipt)}</span>
          {receipt.at && <time dateTime={receipt.at}>{shortDate(receipt.at, bridge.locale())}</time>}
          {receipt.note && <p dir="auto">{receipt.note}</p>}
        </div>
      </li>)}
    </ol>
  </Section>;
}

/** A decision's full record in one column: title and pill, the labelled facts, Why, the document body, then every
 * relation and the activity. Opened from an inline chip that folds in more relations (`landing`), it starts at
 * Links. Accept and Reject sit in the footer at the record's end; the record and footer scroll as one page. */
export function DecisionDetail({ card, onDecided, landing }: { card: DecisionCard; onDecided?: (result: ToolResultLike) => void; landing?: Landing }) {
  const { document } = card;
  const { actions, notice } = useDecide(card, onDecided);
  const relations = useRef<HTMLElement>(null);
  const recovered = useRef("");
  // Fullscreen on some hosts arrives without the link titles (they survive only in a later read).
  useEffect(() => {
    const id = card.document.id;
    if (!id || !bridge.isFullscreen() || recovered.current === id) return;
    const titled = card.links.some(link => link.title && link.title !== "Untitled");
    if (titled) return;
    recovered.current = id;
    let live = true;
    void readDecision(id, card.project).then(({ result, model }) => {
      if (!live || model.kind !== "decision" || !model.links.length) return;
      (onDecided ?? bridge.showFollowUp)(result);
    });
    return () => { live = false; };
  }, [card.document.id, card.links, card.project, onDecided]);
  const toRelations = () => {
    relations.current?.scrollIntoView({ block: "start" });
    relations.current?.focus({ preventScroll: true });
  };
  useEffect(() => {
    if (!landing?.current) return;
    landing.current = false;
    requestAnimationFrame(toRelations);
  }, [landing]);
  return <div className="mcp-apps-detail">
    <div className="mcp-apps-stack mcp-apps-detail-body">
      <div className="mcp-apps-stack-tight">
        <Heading title={document.title} pill={decisionLabel(document)} />
        {document.typeLabel && <p className="mcp-apps-muted">{document.typeLabel}</p>}
      </div>
      <Facts card={card} />
      {document.rationale && <Section label={CARD_WORDS.why}><p className="mcp-apps-prose" dir="auto">{document.rationale}</p></Section>}
      {document.body && <MarkdownView content={document.body} frontmatter={false} compact omitTitle={document.title} />}
      <Relations card={card} ref={relations} />
      <Activity card={card} />
    </div>
    <div className="mcp-apps-footer">
      {actions.length > 0 && document.linkWarning && <p className="mcp-apps-prose">{document.linkWarning}</p>}
      {notice}
      <Actions actions={actions} />
    </div>
  </div>;
}

/** The inline card, main's: title, standing pill and Expand on one row; the reason line (its type, then why it holds),
 * or a rejecting or retiring person's note in its place; the chip row; Accept and Reject on a decidable card (its
 * title opens Hamster), else Open in Hamster. */
function Compact({ card, landing }: { card: DecisionCard; landing: Landing }) {
  const { document } = card;
  const { actions, exit, notice, pending, decides } = useDecide(card, bridge.showFollowUp);
  const root = useRef<HTMLDivElement>(null);
  useRereadOnView(root, document.id, pending, decides);
  const row = exit ? [studioAction(exit)] : actions.length ? actions : [studioAction(document.studioUrl, studioLabel(document.standing))];
  const context = () => void bridge.updateModelContext(decisionContext(document));
  const note = decisionNote(card);
  const { person } = inlineChips(card, bridge.locale());
  return <CardFrame full={false} ref={root}>
    <Heading title={document.title} pill={decisionLabel(document)} href={actions.length ? document.studioUrl || undefined : undefined}
      trailing={<ExpandButton then={context} />} />
    {note ? <p className="mcp-apps-muted mcp-apps-clamp-2" dir="auto"><span className="mcp-apps-lines"><span className="sr-only">{CARD_WORDS.note}</span>{note}</span></p>
      : (document.typeLabel || document.rationale) && <p className="mcp-apps-prose mcp-apps-clamp-3" dir="auto"><span className="mcp-apps-lines">
        {document.typeLabel && <span className="mcp-apps-muted">{document.typeLabel}{document.rationale && " · "}</span>}{document.rationale}
      </span></p>}
    <ChipRow card={card} landing={landing} then={context} />
    {actions.length > 0 && document.linkWarning && <p className="mcp-apps-prose">{document.linkWarning}</p>}
    {notice}
    <Actions actions={row} byline={person && <Byline person={person} />} />
  </CardFrame>;
}

export function Decision({ card, full }: { card: DecisionCard; full: boolean }) {
  const landing = useRef(false);
  if (!full) return <Compact card={card} landing={landing} />;
  return <CardFrame full studioUrl={card.document.studioUrl} studioLabel={studioLabel(card.document.standing, card.canDecide)}>
    <DecisionDetail card={card} onDecided={bridge.showFollowUp} landing={landing} />
  </CardFrame>;
}
