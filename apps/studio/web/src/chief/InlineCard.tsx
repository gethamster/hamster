import type { ReactNode } from "react";
import { ArrowDown, ExternalLink, FolderGit2 } from "lucide-react";
import { isSafeCardUrl, type InlineCard as Descriptor, type InlineCardKind } from "../agent-events";
import { ChiefGitHubCard } from "./ChiefGitHubCard";
import {
  CaptureCard,
  DecisionCard,
  DecisionsCard,
  GuidanceCard,
  MessageCard,
  ThreadCard,
  ThreadsCard,
} from "./cards/ChiefDescriptorCards";

type Props = { orgId: string; projectId: string; card: Descriptor; revision: number; onSaved?: (savedRepos: string[]) => void };

const renderSourceCard = ({ orgId, projectId, card, revision, onSaved }: Props) =>
  <ChiefGitHubCard orgId={orgId} projectId={card.projectId || projectId} provider={card.provider}
    sourceReady={card.sourceReady} ourGitCreationAvailable={card.ourGitCreationAvailable} openPicker={card.openPicker} newRepository={card.newRepository} revision={revision} onSaved={onSaved} />;

/** Dedicated inline card renderers keyed by `CardKind`. Any declared kind without a dedicated
 * widget here renders via `LinkCard` below (`summary` + safe `link` fallback). */
export const CARDS: Partial<Record<InlineCardKind, (props: Props) => ReactNode>> = {
  github: renderSourceCard,
  source: renderSourceCard,
  decisions: ({ card }) => <DecisionsCard card={card} />,
  decision: ({ projectId, card }) => <DecisionCard card={card} projectId={card.projectId || projectId} />,
  thread: ({ card }) => <ThreadCard card={card} />,
  threads: ({ card }) => <ThreadsCard card={card} />,
  guidance: ({ card }) => <GuidanceCard card={card} />,
  capture: ({ card }) => <CaptureCard card={card} />,
  message: ({ card }) => <MessageCard card={card} />,
};

/** Generic link fallback for any card kind that does not have a dedicated inline widget yet. */
export function LinkCard({ card }: { card: Descriptor }) {
  const summary = card.summary?.trim();
  const title = card.title?.trim();
  const trimmedUrl = card.link?.url?.trim();
  const link = card.link && trimmedUrl && isSafeCardUrl(trimmedUrl) ? { url: trimmedUrl, label: card.link.label?.trim() || "Open in Hamster" } : undefined;
  if (!summary && !link) return null;
  const isExternal = !!link && (link.url.startsWith("https://") || link.url.startsWith("http://"));
  return <div data-chief-inline-link-card={card.kind}
    className="mt-2 flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border bg-card px-3.5 py-2.5 text-sm text-card-foreground">
    <div className="min-w-0 flex-1 space-y-0.5">
      {title && <div className="truncate font-medium text-foreground">{title}</div>}
      {summary && <div className="text-xs text-muted-foreground">{summary}</div>}
    </div>
    {link && <a href={link.url} target={isExternal ? "_blank" : undefined} rel={isExternal ? "noopener noreferrer" : undefined}
      className="inline-flex shrink-0 cursor-pointer items-center gap-1.5 rounded-md border border-border bg-secondary px-2.5 py-1.5 text-xs font-medium text-secondary-foreground transition-colors hover:bg-secondary/80 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">
      <span>{link.label}</span>
      <ExternalLink className="size-3.5 shrink-0" aria-hidden />
    </a>}
  </div>;
}

export function inlineCardReceiptLabel(kind: InlineCardKind, provider?: string): string {
  if (kind === "github" || kind === "source") {
    if (provider === "our_git") return "Built-in Git card moved below";
    if (provider === "github") return "GitHub card moved below";
    return "Source card moved below";
  }
  switch (kind) {
    case "decisions": return "Decisions card moved below";
    case "decision": return "Decision card moved below";
    case "thread": return "Thread card moved below";
    case "threads": return "Threads card moved below";
    case "guidance": return "Guidance card moved below";
    case "capture": return "Capture card moved below";
    case "message": return "Message card moved below";
    default: return "Card moved below";
  }
}

export function InlineCard(props: Props) {
  const renderer = CARDS[props.card.kind];
  return renderer ? renderer(props) : <LinkCard card={props.card} />;
}

/** Compact static placeholder left under an earlier turn once the single live card moves below. */
export function InlineCardReceipt({ kind, provider, onJump }: { kind: InlineCardKind; provider?: string; onJump: () => void }) {
  return <button type="button" data-chief-inline-card-receipt={kind} onClick={onJump}
    className="mt-2 flex w-full cursor-pointer items-center gap-2 rounded-lg border border-border/70 bg-muted/40 px-3 py-2 text-left text-xs text-muted-foreground transition-colors hover:bg-muted/70 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">
    <FolderGit2 className="size-4 shrink-0" aria-hidden />
    <span>{inlineCardReceiptLabel(kind, provider)}</span>
    <ArrowDown className="ml-auto size-3.5 shrink-0" aria-hidden />
  </button>;
}
