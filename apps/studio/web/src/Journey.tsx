import { FileText, MessageCircle, CheckCheck, Rocket, AppWindow, Activity } from "lucide-react";
import { Button } from "@/components/ui/button";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { ArtifactMessageLinks } from "./components/ArtifactMessageLinks";
import { historyTimeline, formatHistoryDate } from "./history-timeline.mjs";
import { lifecycleFor } from "./lifecycle.mjs";
import { jobsFor } from "./jobs.mjs";
import { createThread } from "./workflow.mjs";
import "./journey.css";
type Thread = ReturnType<typeof createThread>;
export function Journey({ thread, onOpenArtifact }: {
  thread: Thread;
  onOpenArtifact: (id: string) => void;
}) {
  const events = historyTimeline(thread.records.events, thread.records.artifacts, jobsFor(thread).artifacts, { approvals: thread.records.approvals, signoffs: jobsFor(thread).signoffs, members: thread.members, lifecycleEvents: lifecycleFor(thread)?.events ?? [] });
  return (
    <section className="journey">
      <PanelContentHeader title="History" />
      <ol role="list" className="journey-events">
        {events.map(event => {
          const Icon = event.id.startsWith("artifact:") || event.files.length ? FileText
            : /approv/i.test(event.title) ? CheckCheck
            : /releas/i.test(event.title) ? Rocket
            : /prototype/i.test(event.title) ? AppWindow : Activity;
          return (
          <li key={event.id}>
            <time className="journey-date" dateTime={event.at}>{formatHistoryDate(event.at)}</time>
            <span className="journey-marker"><Icon size={16} aria-hidden="true" /></span>
            <div className="journey-event-content">
              <div className="journey-event-heading">
                {event.id.startsWith("artifact:") ? (
                  <Button variant="ghost" size="sm" className="journey-artifact-title" onClick={() => onOpenArtifact(event.files[0].id)}>{event.title}</Button>
                ) : <strong>{event.title}</strong>}
              </div>
              {!event.id.startsWith("artifact:") && <ArtifactMessageLinks files={event.files} onOpen={onOpenArtifact} />}
            </div>
          </li>
        );})}
        <li>
          <span className="journey-date" />
          <span className="journey-marker"><MessageCircle size={16} aria-hidden="true" /></span>
          <div>
            <div className="journey-event-heading"><strong>Thread started</strong></div>
            <p>{thread.title}</p>
          </div>
        </li>
      </ol>
    </section>
  );
}
