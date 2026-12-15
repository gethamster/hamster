import { useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import { cn } from "cn";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { milestoneDotClass } from "./MilestoneBadge";
import { summaryMilestones, type MilestoneTarget, type ThreadMilestone } from "../thread-milestones.mjs";

/**
 * Compact collapsible "Where things stand" milestone summary card at the top of the thread pane.
 * Explicitly groups milestones into Done (muted) vs. Remaining (emphasized with who it waits on),
 * strictly caps visible items at 4 by default with an in-place "+N later milestones" overflow,
 * and auto-collapses to a single slim line when all milestones are settled.
 */
export function WhereThingsStand({
  milestones,
  onSelectMilestone,
}: {
  milestones: ThreadMilestone[];
  onSelectMilestone?: (target: MilestoneTarget) => void;
}) {
  const doneTotal = milestones.filter(item => item.status === "done").length;
  const remainingTotal = milestones.length - doneTotal;

  // Smart default collapse: expanded when items remain; slim 1-line summary when all done.
  const [collapsed, setCollapsed] = useState(() => remainingTotal === 0);
  const [expandedOverflow, setExpandedOverflow] = useState(false);

  if (!milestones.length) return null;

  const { visible, overflow } = summaryMilestones(milestones, 4);
  const shown = expandedOverflow ? milestones : visible;
  const doneItems = shown.filter(item => item.status === "done");
  const remainingItems = shown.filter(item => item.status !== "done");
  const hasBothGroups = doneItems.length > 0 && remainingItems.length > 0;

  const summaryRatio = remainingTotal === 0
    ? `All done · ${milestones.length} milestone${milestones.length === 1 ? "" : "s"}`
    : `${doneTotal} done · ${remainingTotal} remaining`;

  const renderRow = (item: ThreadMilestone, isDone: boolean) => (
    <li key={item.key} className="min-w-0">
      <button
        type="button"
        data-milestone-row={item.kind}
        data-milestone-group={isDone ? "done" : "remaining"}
        onClick={() => onSelectMilestone?.(item.target)}
        className="group/ms flex w-full min-w-0 items-start gap-2 rounded-control px-2 py-1 text-left transition-colors hover:bg-hover focus-visible:bg-hover"
      >
        <span
          className={cn("mt-1.5 size-1.5 shrink-0 rounded-full", milestoneDotClass(item.status))}
          aria-hidden="true"
        />
        <span className="grid min-w-0 flex-1 gap-0.5">
          <span className="flex min-w-0 items-baseline gap-1 text-xs leading-4">
            <span className={cn("shrink-0 font-medium", isDone ? "text-muted-foreground" : "text-foreground")}>
              {item.stageLabel} →
            </span>
            <span className={cn("min-w-0 truncate", isDone ? "text-muted-foreground group-hover/ms:text-foreground" : "font-medium text-foreground")}>
              {item.title}
            </span>
          </span>
          {item.meta && (
            <span className="truncate text-xs leading-4 text-muted-foreground">
              {item.meta}
            </span>
          )}
        </span>
      </button>
    </li>
  );

  return (
    <section
      aria-label="Where things stand"
      data-where-things-stand
      data-collapsed={collapsed ? "true" : "false"}
      className="where-things-stand mt-2 mb-1 rounded-panel border border-border bg-surface-subtle px-3 py-2"
    >
      <header className="flex items-center justify-between gap-2">
        <button
          type="button"
          data-wts-toggle
          aria-expanded={!collapsed}
          onClick={() => setCollapsed(current => !current)}
          className="flex min-w-0 items-center gap-1.5 rounded-control px-1 py-0.5 text-left text-xs font-semibold tracking-tight text-foreground transition-colors hover:bg-hover focus-visible:bg-hover"
        >
          {collapsed
            ? <ChevronRight className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
            : <ChevronDown className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />}
          <span className="truncate">Where things stand</span>
        </button>
        <Badge
          variant="outline"
          data-wts-ratio
          className="h-5 shrink-0 rounded-pill border-border bg-surface-panel px-2 text-xs font-medium text-muted-foreground tabular-nums"
        >
          {summaryRatio}
        </Badge>
      </header>

      {!collapsed && (
        <div className="mt-2">
          <div className={cn("grid gap-2", hasBothGroups && "sm:grid-cols-2 sm:gap-3", expandedOverflow && "max-h-56 overflow-y-auto pr-1")}>
            {remainingItems.length > 0 && (
              <div data-wts-section="remaining" className="min-w-0">
                <div className="mb-1 px-2 text-label font-medium text-foreground uppercase">
                  Remaining
                </div>
                <ul className="m-0 grid list-none gap-0.5 p-0" role="list">
                  {remainingItems.map(item => renderRow(item, false))}
                </ul>
              </div>
            )}

            {doneItems.length > 0 && (
              <div
                data-wts-section="done"
                className={cn("min-w-0", hasBothGroups && "sm:border-l sm:border-border sm:pl-3")}
              >
                <div className="mb-1 px-2 text-label font-medium text-muted-foreground uppercase">
                  Done
                </div>
                <ul className="m-0 grid list-none gap-0.5 p-0" role="list">
                  {doneItems.map(item => renderRow(item, true))}
                </ul>
              </div>
            )}
          </div>

          {overflow.length > 0 && (
            <footer className="mt-2 border-t border-border pt-1.5">
              <Button
                type="button"
                variant="ghost"
                size="xs"
                data-milestone-overflow
                aria-expanded={expandedOverflow}
                onClick={() => setExpandedOverflow(current => !current)}
                className="h-6 w-full justify-start gap-1.5 rounded-control px-2 text-xs font-medium text-muted-foreground hover:bg-hover hover:text-foreground"
              >
                {expandedOverflow
                  ? <ChevronDown className="size-3.5 shrink-0" aria-hidden="true" />
                  : <ChevronRight className="size-3.5 shrink-0" aria-hidden="true" />}
                <span>
                  {expandedOverflow
                    ? "Show top 4 milestones"
                    : `+${overflow.length} later milestone${overflow.length === 1 ? "" : "s"}`}
                </span>
              </Button>
            </footer>
          )}
        </div>
      )}
    </section>
  );
}
