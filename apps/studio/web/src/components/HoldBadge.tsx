import { PauseCircle } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import type { ActiveHold } from "../thread-timeline.mjs";
import { HelpWaiting } from "./HelpLabel";

/** When a hold's backstop passes, in the reader's own time. */
function until(at: string): string {
  const date = new Date(at);
  return Number.isNaN(date.getTime()) ? "" : date.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

/**
 * On the thread's header: each hold placed from this thread that is in force, by what it holds.
 * A hold ends with its cause (the thread closing or its release check passing) or when lifted;
 * the time shown is only the backstop for a hold nobody remembers. Nothing shows without holds.
 */
export function HoldBadges({ holds }: { holds: ActiveHold[] }) {
  return holds.map((hold) => (
    <Badge
      key={hold.holdId}
      variant="outline"
      className="max-w-full text-muted-foreground"
      title={`${hold.by ? `${hold.by} holds ${hold.holds}. ` : ""}It ends with its cause or when lifted; backstop ${until(hold.expiresAt)}.`}
    >
      <PauseCircle aria-hidden="true" />
      <span className="truncate">Held: {hold.holds}</span>
    </Badge>
  ));
}

/**
 * Under the thread's title: help waiting for the owner and holds in force, as quiet badges.
 * A thread nobody helped and that holds nothing shows nothing here.
 */
export function ThreadStanding({ help, holds }: { help: number; holds: ActiveHold[] }) {
  if (help === 0 && holds.length === 0) return null;
  return (
    <div className="mb-3 flex flex-wrap items-center gap-1.5" aria-label="Help and holds on this thread">
      <HelpWaiting count={help} />
      <HoldBadges holds={holds} />
    </div>
  );
}
