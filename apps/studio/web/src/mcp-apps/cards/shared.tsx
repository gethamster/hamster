import { useId, useState, useSyncExternalStore, type ReactNode, type Ref } from "react";
import { FileCheck2, FileClock, FileText, FileX2, Maximize2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyList } from "@/components/EmptyList";
import { ListRow } from "@/components/ListRow";
import { StatusPill, type StatusTone } from "@/components/StatusPill";
import { standingLabel } from "../../knowledge.mjs";
import { PersonAvatar } from "@/components/PersonAvatar";
import { INLINE_ROWS, MORE_ROWS, rowMeta, type ActionOutcome, type DecisionRow, type ErrorCard } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";

/** `id` keys the button when labels may repeat, such as a question's options. A `disabled` action stays focusable
 * (`aria-disabled`) and ignores clicks; a `busy` one is the action running, whose label says so. `busyLabel` is the
 * label it shows while it runs, so the button is sized for both. */
export type Action = { id?: string; label: string; onClick: () => void; primary?: boolean; disabled?: boolean; busy?: boolean; busyLabel?: string };

/** The card's actions, at most `max` (two by default), primary first. `byline` (who stands behind the card) sits at
 * the row's end; when it doesn't fit beside the buttons it wraps under them, and the buttons keep their width. */
export function Actions({ actions, max = 2, byline }: { actions: (Action | false | "" | null | undefined)[]; max?: number; byline?: ReactNode }) {
  const shown = actions.filter((action): action is Action => !!action).slice(0, max);
  if (!shown.length) return null;
  const buttons = shown.map(action => {
    const label = action.busy && action.busyLabel ? action.busyLabel : action.label;
    const other = action.busy ? action.label : action.busyLabel;
    return <Button key={action.id ?? action.label} variant={action.primary ? "default" : "outline"} className={action.primary ? "mcp-apps-primary" : "mcp-apps-secondary"}
      aria-disabled={action.disabled || undefined} aria-busy={action.busy || undefined}
      onClick={() => { if (!action.disabled) action.onClick(); }}>
      {other ? <span className="mcp-apps-label-stack"><span>{label}</span><span aria-hidden>{other}</span></span> : label}
    </Button>;
  });
  if (!byline) return <div className="mcp-apps-actions" data-actions>{buttons}</div>;
  return <div className="mcp-apps-actions mcp-apps-actions-byline" data-actions>
    <div className="mcp-apps-action-buttons">{buttons}</div>
    {byline}
  </div>;
}

/** The card's Studio page as its primary action. */
export function studioAction(url: string, label = "Open in Hamster"): Action | false {
  return !!url && { label, primary: true, onClick: () => void bridge.open(url) };
}

/** A proposal is reviewed in Studio, where people accept or reject it, unless the card decides it itself;
 * anything else is opened there. */
export function studioLabel(standing: string, decidable = false) {
  return standing === "proposed" && !decidable ? "Review in Hamster" : "Open in Hamster";
}

/** One card action at a time, such as answering a question or deciding a proposal. `run(key, send)` marks the action
 * `key` busy and locks the others; a screen reader hears `progress` while it runs (one word for every action, or one
 * per `key`) and `done(key)` once it landed. A failure says why on its own row (`notice`), linking Studio when it may
 * be retried and names it; when retrying can't help the actions stay locked and `exit` is the Studio page to act on
 * instead. A calm outcome is a notice, not an error. */
export function useCardAction(progress: string | ((key: string) => string), done?: (key: string) => string) {
  const [busy, setBusy] = useState<string | null>(null);
  const [failure, setFailure] = useState<ActionOutcome | null>(null);
  const [landed, setLanded] = useState("");
  const run = async (key: string, send: () => Promise<ActionOutcome>) => {
    if (busy) return;
    setBusy(key);
    setFailure(null);
    setLanded("");
    const outcome = await send();
    setBusy(null);
    if (!outcome.done) setFailure(outcome);
    else if (done) setLanded(done(key));
  };
  const locked = busy !== null || (failure !== null && !failure.retry);
  const exit = failure && !failure.retry ? failure.studioUrl ?? "" : "";
  const status = busy ? typeof progress === "string" ? progress : progress(busy) : landed;
  const notice = <>
    {failure && <p className="mcp-apps-prose" role={failure.calm ? "status" : "alert"}>
      {failure.retry && failure.studioUrl ? <a href={failure.studioUrl} className="mcp-apps-title-link" onClick={event => { event.preventDefault(); void bridge.open(failure.studioUrl!); }}>{failure.message}</a> : failure.message}
    </p>}
    <p className="sr-only" role="status">{status}</p>
  </>;
  return { run, busy, locked, exit, notice };
}

/** A list's overflow as a text action: every row in place (`inPlace`), with Show less to fold it back, on a host that
 * grows lists in place (`expandsInPlace`); elsewhere every row fullscreen when the host can expand, or no action. */
export function useShowAll(): { inPlace: boolean; action: Action | false } {
  const [inPlace, setInPlace] = useState(false);
  if (!bridge.expandsInPlace()) return { inPlace: false, action: bridge.canExpand() && { label: "Show all", onClick: () => void bridge.expand() } };
  return { inPlace, action: { label: inPlace ? "Show less" : "Show all", onClick: () => setInPlace(!inPlace) } };
}

/** The host's fullscreen as a compact icon button at the heading's end; nothing when the host has none. */
export function ExpandButton({ then }: { then?: () => void }) {
  if (!bridge.canExpand()) return null;
  return <Button variant="ghost" size="icon-sm" aria-label="Expand" title="Expand" onClick={() => void bridge.expand().then(then)}><Maximize2 /></Button>;
}

/** A card's title with its status beside it, and `trailing` controls at its end on the title's first line. With
 * `href`, the title opens that Studio page; linked or not, the title's box is the same height. The pill sits in a slot
 * one title line tall, so it centres on the title's first line, after its last word or on a line of its own. */
export function Heading({ title, pill, tone, as: Tag = "h2", href, trailing }: { title: string; pill?: ReactNode; tone?: StatusTone; as?: "h1" | "h2"; href?: string; trailing?: ReactNode }) {
  const heading = <div className="mcp-apps-heading">
    <Tag className="mcp-apps-title" dir="auto">
      {href ? <a href={href} className="mcp-apps-title-link" onClick={event => { event.preventDefault(); void bridge.open(href); }}>{title}</a> : title}
    </Tag>
    {pill && <span className="mcp-apps-pill-slot"><StatusPill tone={tone}>{pill}</StatusPill></span>}
  </div>;
  if (!trailing) return heading;
  return <div className="mcp-apps-heading-row">{heading}<div className="mcp-apps-heading-end">{trailing}</div></div>;
}

/** A labelled reference to another document: a link to it in Studio when it has a page there (`href`), a button
 * (`onClick`, spoken as `name`) when it opens something else, else plain text. `more` is a trailing count of the
 * other relations it folds in ("+2"). */
export function Chip({ label, title, href, onClick, more, name }: { label: string; title: string; href?: string; onClick?: () => void; more?: string; name?: string }) {
  const content = <>
    <span className="mcp-apps-chip-label">{label}</span>
    <span className="mcp-apps-chip-title" dir="auto">{title}{more && <>{"\u00a0"}<span className="mcp-apps-chip-more">{more}</span></>}</span>
  </>;
  if (onClick) return <button type="button" className="mcp-apps-chip" aria-label={name} onClick={onClick}>{content}</button>;
  return href
    ? <a href={href} className="mcp-apps-chip" onClick={event => { event.preventDefault(); void bridge.open(href); }}>{content}</a>
    : <span className="mcp-apps-chip">{content}</span>;
}

export function Section({ label, children }: { label: string; children: ReactNode }) {
  const id = useId();
  return <section className="mcp-apps-section" aria-labelledby={id}>
    <h3 id={id} className="mcp-apps-label">{label}</h3>
    {children}
  </section>;
}

export function Rows({ children }: { children: ReactNode }) {
  return <div className="mcp-apps-rows">{children}</div>;
}

const STANDING_ICONS: Record<string, ReactNode> = {
  accepted: <FileCheck2 size={16} />,
  proposed: <FileClock size={16} />,
  historical: <FileX2 size={16} />,
};

/** A document's standing as an icon: a check for accepted guidance, a clock for a proposal, a cross for history. */
export function standingIcon(standing: string) {
  return STANDING_ICONS[standing] ?? <FileText size={16} />;
}

/** A list row: the title, then a proposal's "Awaiting your decision · Jordan Kim" when the person can decide here
 * (`canDecide`, the list's) or its proposer and date, and for any other row its type and why it holds; its standing
 * on the right, unless the row sits under a section already named for it (`grouped`). */
export function DecisionListRow({ decision, canDecide, grouped, onOpen }: { decision: DecisionRow; canDecide: boolean; grouped?: boolean; onOpen?: (decision: DecisionRow) => void }) {
  const meta = rowMeta(decision, canDecide, bridge.locale());
  const subtitle = [decision.projectName, meta.text].filter(Boolean).join(" · ");
  const subtitleName = [decision.projectName, meta.name].filter(Boolean).join(", ");
  return <ListRow
    icon={standingIcon(decision.standing)}
    title={decision.title}
    subtitle={subtitle || undefined}
    subtitleName={meta.name !== meta.text ? subtitleName : undefined}
    subtitleLead={meta.person && <PersonAvatar name={meta.person.actor} className="mcp-apps-avatar" />}
    trailing={!grouped && <StatusPill>{standingLabel(decision.standing)}</StatusPill>}
    onClick={() => onOpen ? onOpen(decision) : void bridge.open(decision.studioUrl)}
  />;
}

export function ErrorState({ card }: { card: ErrorCard }) {
  return <EmptyList role="alert" message={card.hint ? `${card.message} ${card.hint}` : card.message} />;
}

/** The one link from a card to its page in Studio. */
export function StudioButton({ url, label = "Open in Hamster" }: { url: string; label?: string }) {
  return <Button variant="outline" className="mcp-apps-secondary" onClick={() => void bridge.open(url)}>{label}</Button>;
}

/** Every card's frame. Inline: a padded card, `ref` its root. Fullscreen: the title and the Studio link on top, the
 * page scrolling under it; without `topbar`, a page that heads itself. A host request that failed shows on top of
 * either. */
export function CardFrame({ full, studioUrl, studioLabel = "Open in Hamster", topbar = true, ref, children }: { full: boolean; studioUrl?: string; studioLabel?: string; topbar?: boolean; ref?: Ref<HTMLDivElement>; children: ReactNode }) {
  const { failure } = useSyncExternalStore(bridge.subscribe, bridge.getState);
  const title = bridge.title();
  const notice = failure && <ErrorState card={{ kind: "error", code: "host", message: failure, hint: "" }} />;
  if (!full) return <div ref={ref} className="mcp-apps-card">{notice}{children}</div>;
  return <div className="mcp-apps-full">
    {topbar && <header className="mcp-apps-topbar">
      {title && <h1 className="mcp-apps-topbar-title" dir="auto">{title}</h1>}
      {studioUrl && <StudioButton url={studioUrl} label={studioLabel} />}
    </header>}
    {notice}
    {children}
  </div>;
}

/** Under a list the server cut short: how many of its `total` rows the list shows. */
export function Remainder({ shown, total }: { shown: number; total: number }) {
  if (total <= shown) return null;
  return <p className="mcp-apps-muted">Showing {shown} of {total}.</p>;
}

/** Inline lists show three rows, then eight with Show more. With `showAll` they show three, then every row (`useShowAll`);
 * where that offers no action, the Studio link carries the rest. */
export function useRowLimit(count: number, showAll = false) {
  const [more, setMore] = useState(false);
  const all = useShowAll();
  if (showAll) return { limit: all.inPlace ? count : INLINE_ROWS, inPlace: all.inPlace, action: count > INLINE_ROWS && all.action };
  const limit = more ? MORE_ROWS : INLINE_ROWS;
  return { limit, inPlace: false, action: count > limit && !more && { label: "Show more", onClick: () => setMore(true) } };
}

/** A loading card's placeholder, shaped like what loads: `lines` bars, or a decision card's title bar, pill, two
 * reason lines and chip row (`shape="decision"`). */
export function Skeleton({ lines = 2, shape }: { lines?: number; shape?: "decision" }) {
  if (shape === "decision") return <div className="mcp-apps-skeleton" data-shape="decision" aria-hidden>
    <span data-part="title" /><span data-part="pill" /><span /><span data-part="short" /><span data-part="chips"><span /><span /></span>
  </div>;
  return <div className="mcp-apps-skeleton" aria-hidden>
    {Array.from({ length: lines }, (_, index) => <span key={index} />)}
  </div>;
}
