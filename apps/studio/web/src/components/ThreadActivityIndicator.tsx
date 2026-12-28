import { lazy, Suspense, useLayoutEffect, useRef, useState } from "react";
import { ArrowUpRight, ChevronDown } from "lucide-react";
import { cn } from "cn";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { statusCard } from "../status-card.mjs";
import { threadPullRequest } from "../work-summary-text.mjs";
import type { TeamWorkStatus } from "../thread-shapes";
import { LoadingPulseMark } from "./LoadingPulse";
import { StatusRegion } from "./StatusRegion";

const MarkdownView = lazy(() => import("../MarkdownView").then(module => ({ default: module.MarkdownView })));

type Card = NonNullable<ReturnType<typeof statusCard>>;

const toneClass: Record<string, string> = { Done: "bg-success/16 text-success", Working: "", Stopped: "" };
/** Any other badge is a stage that needs the person (`status-card.mjs`). */
const tone = (state: string) => toneClass[state] ?? "bg-warning/18 text-warning";

const STATUS_LIST = "m-0 grid list-none gap-1 p-0 [&_li]:flex [&_li]:flex-wrap [&_li]:items-center [&_li]:gap-1";
const CHIP = "max-w-full truncate rounded-sm bg-secondary px-2 text-xs";

/** The visible card. The full label stays in the live region beside it, so a screen reader hears it once. */
function StatusCardView({ card, animate, pullRequest, expanded, onToggle }: {
  card: Card;
  animate: boolean;
  pullRequest: { label: string; href: string } | null;
  expanded: boolean;
  onToggle: () => void;
}) {
  // Without a delivered title the progress is the title; a long one expands in place.
  const more = Boolean(card.body) || card.repositories.length > 0 || card.checks.length > 0 || card.title.length > 80 || card.title.includes("\n");
  // Expanded without a delivered title, the whole progress moves to the full-width row below.
  const fullTitle = expanded && !card.body;
  return <>
    {/* The whole row toggles; the chevron button is the keyboard and screen-reader control. */}
    <span className={cn("flex min-w-0 flex-1 basis-0 items-center gap-2", more && "cursor-pointer")} aria-hidden="true" onClick={more ? onToggle : undefined}>
      <Badge className={tone(card.state)} title={card.stage}>{card.state}</Badge>
      {!fullTitle && <span className="thread-status-title min-w-0 truncate font-medium text-foreground">{card.title}</span>}
      {/* In the head row, so going out of date never moves the title. */}
      {card.stale && <span className="shrink-0 text-xs">Status may be out of date</span>}
    </span>
    {/* At the row's end, so the badge and title stay put when work starts or stops. */}
    {animate && <LoadingPulseMark inline data-thread-activity-mark />}
    {pullRequest && <Button variant="outline" size="xs" render={<a href={pullRequest.href} target="_blank" rel="noreferrer" />} nativeButton={false}>
      {pullRequest.label}<ArrowUpRight data-icon="inline-end" aria-hidden="true" />
    </Button>}
    {more && <button
      type="button"
      aria-expanded={expanded}
      aria-label={expanded ? "Show less" : "Show all"}
      title={expanded ? "Show less" : "Show all"}
      onClick={onToggle}
      className="inline-flex h-5 w-4 shrink-0 items-center justify-center rounded-full hover:text-foreground"
    >
      <ChevronDown size={14} aria-hidden="true" className={cn("transition-transform", expanded && "rotate-180")} />
    </button>}
    {expanded && more && <div className="grid max-h-[40vh] basis-full gap-2 overflow-y-auto pt-1">
      {fullTitle && <div className="thread-status-title min-w-0 font-medium text-foreground"><Suspense fallback={<span className="whitespace-pre-wrap">{card.title}</span>}><MarkdownView compact linkifySettings content={card.title} /></Suspense></div>}
      {card.body && <Suspense fallback={<div className="whitespace-pre-wrap">{card.body}</div>}><MarkdownView compact linkifySettings content={card.body} /></Suspense>}
      {card.checks.length > 0 && <ul className={STATUS_LIST} aria-label="Checks">
        {card.checks.map(check => <li key={check.command}>
          <span className={cn("text-xs font-medium", check.passed ? "text-success" : "text-destructive")}>{check.passed ? "Passed" : "Failed"}</span>
          <code>{check.command}</code>
        </li>)}
      </ul>}
      {card.repositories.length > 0 && <ul className={STATUS_LIST} aria-label="Repositories">
        {card.repositories.map(repository => <li key={`${repository.name}:${repository.branch}`}>
          <span className={CHIP}>{repository.name}</span>
          <span className={cn(CHIP, "font-mono")} title={repository.branch}>{repository.branch}</span>
          <span className={cn(CHIP, "font-mono")}>{repository.commit}</span>
          {repository.pullRequest && repository.pullRequest !== pullRequest?.href && <a href={repository.pullRequest} target="_blank" rel="noreferrer">Pull request</a>}
        </li>)}
      </ul>}
    </div>}
  </>;
}

/**
 * A thread's activity: an animated mark while it moves, and its label. An empty label (no activity
 * to report) renders nothing. The mark's space is reserved while still, so the label keeps exactly
 * the same position when the work starts or stops moving. Only a single status the person is
 * following (the open thread, Chief's own response) is a live region; list rows and Chief's thread
 * references are plain text, so one refresh never announces every row at once. In the open thread
 * the status is a tab on top of the composer. A label with progress (`statusCard`) shows there as a
 * card: the attention state, the delivered title (else the progress), the pull request, and a
 * chevron for the rest; any other long label shows one line with a chevron to show all of it.
 */
export function ThreadActivityIndicator({ animate, label, labelVisibility = "visible", surface = "conversation", work, className }: {
  animate: boolean;
  label: string;
  labelVisibility?: "visible" | "sr-only";
  surface?: "conversation" | "list" | "chief" | "chief-response";
  /** The open thread's work, which turns a label with progress into a card. */
  work?: TeamWorkStatus;
  className?: string;
}) {
  const collapsible = surface === "conversation" && labelVisibility === "visible";
  const card = collapsible ? statusCard(label, work) : null;
  const [expanded, setExpanded] = useState(false);
  const [overflows, setOverflows] = useState(false);
  const textRef = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const element = textRef.current;
    // Measure only while collapsed: the expanded label never overflows, and the chevron must stay.
    if (!collapsible || card || expanded || !element) return;
    const measure = () => setOverflows(element.scrollWidth > element.clientWidth);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, [collapsible, Boolean(card), expanded, label]);
  if (!label) return null;
  const live = surface === "conversation" || surface === "chief-response";
  const hidden = labelVisibility === "sr-only" || card ? "sr-only" : undefined;
  const toggle = collapsible && !card && (overflows || expanded);
  const text = live
    ? <StatusRegion inline aria-live="polite" className={hidden}>{label}</StatusRegion>
    : <span className={hidden}>{label}</span>;
  // In the open thread the status is a tab on the composer (the `thread-activity-tab` class squares the composer pill under it); while
  // attachments sit between them, the tab closes into its own box. The
  // live region keeps its place in both forms, so switching to a card does not remount it.
  return <span data-thread-activity={surface} className={cn("max-w-full gap-2 text-sm text-muted-foreground", collapsible ? "thread-activity-tab flex rounded-t-lg border border-b-0 p-2 has-[+.chat-composer>.composer-attachments]:mb-2 has-[+.chat-composer>.composer-attachments]:rounded-b-lg has-[+.chat-composer>.composer-attachments]:border-b" : "inline-flex", card && "flex-wrap gap-x-2 gap-y-1", expanded ? "items-start" : "items-center", className)}>
    {card ? null : animate
      ? <LoadingPulseMark inline data-thread-activity-mark />
      // The same mark, invisible and still, so the label keeps its box and baseline exactly. The
      // outlined box keeps equal insets instead, so its label moves over when work starts. A card
      // puts its mark at the row's end instead (StatusCardView).
      : !collapsible && <LoadingPulseMark inline className="invisible animate-none" />}
    {collapsible
      ? <span ref={textRef} className={cn(card ? "contents" : "block min-w-0", !card && !expanded && "truncate")}>{text}</span>
      : text}
    {card && <StatusCardView card={card} animate={animate} pullRequest={threadPullRequest(work)} expanded={expanded} onToggle={() => setExpanded(value => !value)} />}
    {toggle && <button
      type="button"
      aria-expanded={expanded}
      aria-label={expanded ? "Show less" : "Show all"}
      title={expanded ? "Show less" : "Show all"}
      onClick={() => setExpanded(value => !value)}
      className="inline-flex h-5 w-4 shrink-0 items-center justify-center rounded-full hover:text-foreground"
    >
      <ChevronDown size={14} aria-hidden="true" className={cn("transition-transform", expanded && "rotate-180")} />
    </button>}
  </span>;
}
