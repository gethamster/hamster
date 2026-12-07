import type { ReactNode } from "react";
import { ArrowDown, FolderGit2 } from "lucide-react";
import type { InlineCard as Descriptor, InlineCardKind } from "../agent-events";
import { ChiefGitHubCard } from "./ChiefGitHubCard";

type Props = { orgId: string; projectId: string; card: Descriptor; revision: number; onSaved?: (savedRepos: string[]) => void };

/** One component per inline card kind. A new card adds its kind to `InlineCardKind` and its
 * component here, and shows in the same slot under Chief's reply. */
const CARDS: { [Kind in InlineCardKind]: (props: Props) => ReactNode } = {
  github: ({ orgId, projectId, card, revision, onSaved }) =>
    <ChiefGitHubCard orgId={orgId} projectId={card.projectId || projectId} provider={card.provider}
      sourceReady={card.sourceReady} ourGitCreationAvailable={card.ourGitCreationAvailable} openPicker={card.openPicker} newRepository={card.newRepository} revision={revision} onSaved={onSaved} />,
};

export function inlineCardReceiptLabel(kind: InlineCardKind, provider?: string): string {
  if (kind === "github") {
    if (provider === "our_git") return "Built-in Git card moved below";
    if (provider === "github") return "GitHub card moved below";
    return "Source card moved below";
  }
  return "Card moved below";
}

export function InlineCard(props: Props) {
  return CARDS[props.card.kind]?.(props) ?? null;
}

/** Compact static placeholder left under an earlier turn once the single live card moves below. */
export function InlineCardReceipt({ kind, provider, onJump }: { kind: InlineCardKind; provider?: string; onJump: () => void }) {
  return <button type="button" data-chief-inline-card-receipt={kind} onClick={onJump}
    className="mt-2 flex w-full items-center gap-2 rounded-lg border border-border/70 bg-muted/40 px-3 py-2 text-left text-xs text-muted-foreground transition-colors hover:bg-muted/70 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">
    <FolderGit2 className="size-4 shrink-0" aria-hidden />
    <span>{inlineCardReceiptLabel(kind, provider)}</span>
    <ArrowDown className="ml-auto size-3.5 shrink-0" aria-hidden />
  </button>;
}
