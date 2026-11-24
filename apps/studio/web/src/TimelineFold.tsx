import type { ReactNode } from "react";
import { ChevronRight } from "lucide-react";
import { foldRuns } from "./timeline-fold.mjs";
import type { TimelineEvent } from "./thread-timeline.mjs";
import "./timeline-event.css";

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

/** A folded run of system lines: its summary as one small line; opening it shows every line. */
export function TimelineFold({ summary, children }: { summary: string; children: ReactNode }) {
  return <details className="timeline-fold">
    <summary className="timeline-event" data-level="system">
      <ChevronRight size={14} aria-hidden="true" className="timeline-event-icon timeline-fold-chevron" />
      <span className="timeline-event-line" dir="auto">{summary}</span>
    </summary>
    <div className="timeline-fold-lines">{children}</div>
  </details>;
}
