import { FileText, MessagesSquare, CheckCheck, Rocket, AppWindow, Activity } from "lucide-react";
import { Button } from "@/components/ui/button";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { TimelineRow, TimelineRun } from "./components/TimelineRail";
import { ArtifactMessageLinks } from "./components/ArtifactMessageLinks";
import { historyTimeline, formatHistoryDate } from "./history-timeline.mjs";
import { lifecycleFor } from "./lifecycle.mjs";
import { jobsFor } from "./jobs.mjs";
import type { ThreadDetail } from "./thread-shapes";
export function Journey({ thread, onOpenArtifact, showHeading = true }: {
  thread: ThreadDetail;
  onOpenArtifact: (id: string) => void;
  showHeading?: boolean;
}) {
  const events = historyTimeline(thread.records.events, thread.records.artifacts, jobsFor(thread).artifacts, { approvals: thread.records.approvals, signoffs: jobsFor(thread).signoffs, members: thread.members, lifecycleEvents: lifecycleFor(thread)?.events ?? [] });
  return (
    <section className="journey px-2">
      {showHeading && <PanelContentHeader title="Activity" />}
      <TimelineRun dates role="list" className="journey-events pt-4">
        {events.map(event => {
          const Icon = event.id.startsWith("artifact:") || event.files.length ? FileText
            : /approv/i.test(event.title) ? CheckCheck
            : /releas/i.test(event.title) ? Rocket
            : /prototype/i.test(event.title) ? AppWindow : Activity;
          return (
          <TimelineRow key={event.id} role="listitem" icon={<Icon aria-hidden="true" />}
            date={<time className="journey-date" dateTime={event.at}>{formatHistoryDate(event.at)}</time>}>
              <div className="journey-event-heading min-w-0 wrap-anywhere font-medium">
                {event.id.startsWith("artifact:") ? (
                  <Button variant="ghost" size="sm" className="journey-artifact-title -ml-2 h-auto min-h-6 max-w-full px-2 py-0 text-left whitespace-normal wrap-anywhere" onClick={() => onOpenArtifact(event.files[0].id)}>{event.title}</Button>
                ) : <strong className="font-medium">{event.title}</strong>}
              </div>
              {!event.id.startsWith("artifact:") && <ArtifactMessageLinks files={event.files} onOpen={onOpenArtifact} />}
          </TimelineRow>
        );})}
        <TimelineRow role="listitem" icon={<MessagesSquare aria-hidden="true" />}>
          <strong className="font-medium">Thread started</strong>
          <p className="m-0 text-xs text-muted-foreground wrap-anywhere">{thread.title}</p>
        </TimelineRow>
      </TimelineRun>
    </section>
  );
}
