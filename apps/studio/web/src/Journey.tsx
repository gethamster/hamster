import { useMemo, useState } from "react";
import {
  Activity,
  AppWindow,
  CheckCheck,
  ChevronDown,
  ChevronRight,
  FileText,
  GitPullRequest,
  HelpCircle,
  Images,
  MessageSquare,
  MessagesSquare,
  Rocket,
} from "lucide-react";
import { cn } from "cn";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { TimelineRow, TimelineRun } from "./components/TimelineRail";
import { ArtifactMessageLinks } from "./components/ArtifactMessageLinks";
import { milestoneDotClass } from "./components/MilestoneBadge";
import { historyTimeline, formatHistoryDate } from "./history-timeline.mjs";
import { lifecycleFor } from "./lifecycle.mjs";
import { jobsFor } from "./jobs.mjs";
import {
  activityItems,
  type ActivityItem,
  type MilestoneTarget,
} from "./thread-milestones.mjs";
import type { ThreadDetail } from "./thread-shapes";

function iconForActivity(item: ActivityItem) {
  if (item.kind === "proposed_ux") return AppWindow;
  if (item.kind === "as_built_ux") return Images;
  if (item.kind === "change") return GitPullRequest;
  if (item.kind === "review") return MessageSquare;
  if (item.kind === "decision" || item.kind === "knowledge") return CheckCheck;
  if (item.kind === "question") return HelpCircle;
  if (item.kind === "result") return Rocket;
  return Activity;
}

export function Journey({
  thread,
  onOpenArtifact,
  onJumpToTarget,
  showHeading = true,
}: {
  thread: ThreadDetail;
  onOpenArtifact: (id: string) => void;
  onJumpToTarget?: (target: MilestoneTarget) => void;
  showHeading?: boolean;
}) {
  const [showFullLog, setShowFullLog] = useState(false);

  const unified = useMemo(
    () => activityItems(thread),
    [thread.conversation, thread.media, thread.teamWork, thread.records?.artifacts, thread.knowledgeProposals, thread.holds, thread.members],
  );

  const legacyEvents = useMemo(
    () => historyTimeline(
      thread.records.events,
      thread.records.artifacts,
      jobsFor(thread).artifacts,
      {
        approvals: thread.records.approvals,
        signoffs: jobsFor(thread).signoffs,
        members: thread.members,
        lifecycleEvents: lifecycleFor(thread)?.events ?? [],
      },
    ),
    [thread],
  );

  const milestoneRows = unified.filter(item => item.milestone);
  const routineRows = unified.filter(item => !item.milestone);
  const hasUnified = unified.length > 0;

  const handleSelectTarget = (target: MilestoneTarget) => {
    if (target.type === "artifact") {
      onOpenArtifact(target.artifactId);
      return;
    }
    onJumpToTarget?.(target);
  };

  const renderActivityRow = (item: ActivityItem) => {
    const Icon = iconForActivity(item);
    return (
      <TimelineRow
        key={item.key}
        role="listitem"
        milestone={item.milestone}
        system={!item.milestone}
        icon={item.status
          ? <span className={cn("size-1.5 rounded-full", milestoneDotClass(item.status))} aria-hidden="true" />
          : <Icon aria-hidden="true" />}
        date={item.at ? <time className="journey-date" dateTime={item.at}>{formatHistoryDate(item.at)}</time> : null}
      >
        <div className="journey-event-heading min-w-0 wrap-anywhere">
          {onJumpToTarget || item.target.type === "artifact" ? (
            <button
              type="button"
              onClick={() => handleSelectTarget(item.target)}
              className={cn(
                "m-0 max-w-full cursor-pointer border-0 bg-transparent p-0 text-left wrap-anywhere transition-colors hover:underline focus-visible:rounded-xs focus-visible:bg-hover",
                item.milestone ? "font-medium text-foreground" : "font-normal text-muted-foreground hover:text-foreground",
              )}
            >
              {item.title}
            </button>
          ) : (
            <strong className={item.milestone ? "font-medium text-foreground" : "font-normal text-muted-foreground"}>
              {item.title}
            </strong>
          )}
        </div>
        {item.meta && (
          <p className="m-0 text-xs text-muted-foreground wrap-anywhere">{item.meta}</p>
        )}
      </TimelineRow>
    );
  };

  return (
    <section className="journey px-2">
      {showHeading && <PanelContentHeader title="Activity" />}

      {hasUnified ? (
        <div className="pt-3">
          {routineRows.length > 0 && (
            <Collapsible open={showFullLog} onOpenChange={setShowFullLog} className="mb-3">
              <CollapsibleTrigger
                nativeButton={false}
                render={<div />}
                className="block"
              >
                <button
                  type="button"
                  data-routine-disclosure
                  className="flex w-full items-center justify-center gap-1.5 rounded-control border border-dashed border-border bg-transparent px-3 py-1.5 text-xs font-medium text-muted-foreground transition-colors hover:bg-hover hover:text-foreground focus-visible:bg-hover"
                >
                  {showFullLog
                    ? <ChevronDown className="size-3.5 shrink-0" aria-hidden="true" />
                    : <ChevronRight className="size-3.5 shrink-0" aria-hidden="true" />}
                  <span>
                    {showFullLog
                      ? `Hide ${routineRows.length} routine update${routineRows.length === 1 ? "" : "s"}`
                      : `Show ${routineRows.length} earlier update${routineRows.length === 1 ? "" : "s"}`}
                  </span>
                </button>
              </CollapsibleTrigger>
              <CollapsibleContent keepMounted>
                <TimelineRun dates role="list" className="journey-routine-events pt-3">
                  {routineRows.map(renderActivityRow)}
                </TimelineRun>
              </CollapsibleContent>
            </Collapsible>
          )}

          <TimelineRun dates role="list" className="journey-events pt-1">
            {milestoneRows.map(renderActivityRow)}
            <TimelineRow role="listitem" system icon={<MessagesSquare aria-hidden="true" />}>
              <strong className="font-medium text-foreground">Thread started</strong>
              <p className="m-0 text-xs text-muted-foreground wrap-anywhere">{thread.title}</p>
            </TimelineRow>
          </TimelineRun>
        </div>
      ) : (
        <TimelineRun dates role="list" className="journey-events pt-4">
          {legacyEvents.map(event => {
            const Icon = event.id.startsWith("artifact:") || event.files.length ? FileText
              : /approv/i.test(event.title) ? CheckCheck
              : /releas/i.test(event.title) ? Rocket
              : /prototype/i.test(event.title) ? AppWindow : Activity;
            return (
              <TimelineRow
                key={event.id}
                role="listitem"
                icon={<Icon aria-hidden="true" />}
                date={<time className="journey-date" dateTime={event.at}>{formatHistoryDate(event.at)}</time>}
              >
                <div className="journey-event-heading min-w-0 wrap-anywhere font-medium">
                  {event.id.startsWith("artifact:") ? (
                    <Button
                      variant="ghost"
                      size="sm"
                      className="journey-artifact-title -ml-2 h-auto min-h-6 max-w-full px-2 py-0 text-left whitespace-normal wrap-anywhere"
                      onClick={() => onOpenArtifact(event.files[0].id)}
                    >
                      {event.title}
                    </Button>
                  ) : (
                    <strong className="font-medium">{event.title}</strong>
                  )}
                </div>
                {!event.id.startsWith("artifact:") && (
                  <ArtifactMessageLinks files={event.files} onOpen={onOpenArtifact} />
                )}
              </TimelineRow>
            );
          })}
          <TimelineRow role="listitem" icon={<MessagesSquare aria-hidden="true" />}>
            <strong className="font-medium">Thread started</strong>
            <p className="m-0 text-xs text-muted-foreground wrap-anywhere">{thread.title}</p>
          </TimelineRow>
        </TimelineRun>
      )}
    </section>
  );
}
