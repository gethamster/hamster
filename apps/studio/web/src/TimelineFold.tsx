import { useState, type ReactNode } from "react";
import { ChevronRight } from "lucide-react";
import { cn } from "cn";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { TimelineRow, TimelineRun, useRail } from "./components/TimelineRail";
import { foldRuns } from "./timeline-fold.mjs";
import type { TimelineEvent } from "./thread-timeline.mjs";

type Placed = { at?: string | null; node: ReactNode; event?: TimelineEvent };

/**
 * What sits between two messages, as one run on the timeline rail, with each run of four or more system lines
 * folded into one expandable summary ("▸ Edwin: 2 changes merged, 1 dropped · 7:09 AM – 12:06 PM").
 */
export function foldedNodes(entries: Placed[], locale?: string): ReactNode[] {
  if (!entries.length) return [];
  const key = entries.map(entry => (entry.node as { key?: string } | null)?.key ?? "").join("|");
  return [<TimelineRun key={`run:${key}`} className="my-3">
    {foldRuns(entries, undefined, locale).map(item => item.fold
      ? <TimelineFold key={item.fold.key} summary={item.fold.summary}>{item.fold.entries.map(entry => entry.node)}</TimelineFold>
      : item.entry.node)}
  </TimelineRun>];
}

/** A folded run of system lines: its summary as one row on the rail, the chevron in its node; opening it hangs its
 * lines on the same rail under it. The lines stay in the page while folded, so find in page reaches them. */
export function TimelineFold({ summary, children }: { summary: string; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const rail = useRail();
  return <Collapsible className="timeline-fold" open={open} onOpenChange={setOpen}>
    <CollapsibleTrigger nativeButton={false} render={<div />} className="group/fold block cursor-pointer rounded-md outline-none focus-visible:bg-hover">
      <TimelineRow system continues={open} data-level="system"
        icon={<ChevronRight aria-hidden="true" className={cn("transition-transform", open && "rotate-90")} />}
        className="group-hover/fold:text-secondary-foreground">
        <span className="timeline-event-line wrap-anywhere" dir="auto">{summary}</span>
      </TimelineRow>
    </CollapsibleTrigger>
    <CollapsibleContent keepMounted>
      <TimelineRun top bottom={rail.bottom}>{children}</TimelineRun>
    </CollapsibleContent>
  </Collapsible>;
}
