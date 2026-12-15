import { cn } from "cn";
import { Badge } from "@/components/ui/badge";
import type { MessageMilestoneBadge, MilestoneStatus } from "../thread-milestones.mjs";

export function milestoneDotClass(status: MilestoneStatus): string {
  if (status === "done") return "bg-success";
  if (status === "wait") return "bg-warning";
  return "bg-info";
}

/**
 * Subtle inline milestone pill rendered under key conversation posts
 * (e.g. "Proposed UX", "As-built UX", "Review", "Decision").
 * Uses Studio semantic tokens exclusively.
 */
export function MilestoneBadge({
  badge,
  outgoing = false,
  className,
}: {
  badge: MessageMilestoneBadge;
  outgoing?: boolean;
  className?: string;
}) {
  return (
    <Badge
      variant="outline"
      data-milestone-badge={badge.kind}
      className={cn(
        "milestone-badge h-5 gap-1.5 rounded-pill border-border bg-surface-subtle px-2 text-xs font-medium text-muted-foreground",
        outgoing && "self-end",
        className,
      )}
    >
      <span
        className={cn("size-1.5 shrink-0 rounded-full", milestoneDotClass(badge.status))}
        aria-hidden="true"
      />
      <span>{badge.label}</span>
    </Badge>
  );
}
