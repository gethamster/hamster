import type { ReactNode } from "react";
import { ChevronRight } from "lucide-react";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { foldRuns } from "./timeline-fold.mjs";
import type { TimelineEvent } from "./thread-timeline.mjs";

type Placed = { at?: string | null; node: ReactNode; event?: TimelineEvent };

/**
 * What sits between two messages, with each run of four or more system lines folded into one
 * expandable summary ("▸ Edwin: 2 changes merged, 1 dropped · 7:09 AM – 12:06 PM").
 */
export function foldedNodes(entries: Placed[]): ReactNode[] {
  return foldRuns(entries).map(item => item.fold
    ? <TimelineFold key={item.fold.key} summary={item.fold.summary}>{item.fold.entries.map(entry => entry.node)}</TimelineFold>
    : item.entry.node);
}

/** A folded run of system lines: its summary as one small line, in the system lines' own type and indent; opening
 * it shows every line under it. The lines stay in the page while folded, so find in page reaches them. */
export function TimelineFold({ summary, children }: { summary: string; children: ReactNode }) {
  return <Collapsible className="timeline-fold">
    <CollapsibleTrigger className="timeline-event group/fold my-1 flex w-full cursor-pointer items-start gap-2 rounded-sm border-0 bg-transparent p-0 text-left text-xs text-muted-foreground outline-none hover:text-secondary-foreground focus-visible:text-secondary-foreground"
      data-level="system">
      <ChevronRight aria-hidden="true" className="timeline-event-icon mt-0.5 size-3.5 shrink-0 transition-transform group-data-[panel-open]/fold:rotate-90" />
      <span className="timeline-event-line wrap-anywhere" dir="auto">{summary}</span>
    </CollapsibleTrigger>
    <CollapsibleContent keepMounted className="pl-5.5">{children}</CollapsibleContent>
  </Collapsible>;
}
