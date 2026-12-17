import type { ReactNode } from "react";
import { cn } from "cn";
import { Badge } from "@/components/ui/badge";
import { Shimmer } from "./Shimmer";

/** `tone` adds a small dot beside the words: `waiting` for work a person still has to move, `done` for work that
 * landed, `attention` for work that is stuck, `ended` for work that stopped without landing. The words always say
 * the state, so the dot never carries it alone. `working` shimmers the words while the work they name is still moving. */
export type StatusTone = "waiting" | "done" | "attention" | "ended";
const DOTS: Record<StatusTone, string> = { waiting: "bg-info", done: "bg-success", attention: "bg-warning", ended: "bg-muted-foreground" };
export function StatusPill({ children, tone, working = false }: { children: ReactNode; tone?: StatusTone; working?: boolean }) {
  return <Badge className="status-pill max-w-full text-secondary-foreground" data-tone={tone}>
    <span className="min-w-0 truncate" title={typeof children === "string" ? children : undefined}><Shimmer active={working}>{children}</Shimmer></span>
    {tone && <span className={cn("size-1.5 shrink-0 rounded-full", DOTS[tone])} aria-hidden="true" />}
  </Badge>;
}
