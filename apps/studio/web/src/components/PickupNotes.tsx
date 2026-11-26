import { CheckCheck } from "lucide-react";
import { cn } from "cn";
import type { Pickup } from "../thread-timeline.mjs";

/** When an agent picked a comment up, in the reader's own time, for the line's tooltip. */
function when(at: string): string {
  const date = new Date(at);
  return Number.isNaN(date.getTime()) ? "" : date.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

/** Under a comment or message: each agent that acted on it, who it acted for and what it did,
 * as quiet lines aligned with the bubble ("Picked up by Max's local session: Folded into the
 * revised proposal"). It says nothing about who read it. */
export function PickupNotes({ pickups, outgoing = false }: { pickups: Pickup[]; outgoing?: boolean }) {
  return (
    <ul
      aria-label="Picked up by agents"
      className={cn("chat-message-pickups flex max-w-full flex-col gap-0.5 px-3.5", outgoing && "items-end text-right")}
    >
      {pickups.map((pickup) => (
        <li
          key={pickup.entryId}
          className="flex max-w-full items-start gap-1.5 text-xs text-muted-foreground"
          title={when(pickup.at)}
        >
          <CheckCheck aria-hidden className="mt-0.5 size-3.5 shrink-0" />
          <span className="min-w-0 wrap-anywhere">
            Picked up by <span className="font-medium text-foreground/80">{pickup.as}</span>
            {pickup.note ? `: ${pickup.note}` : ""}
          </span>
        </li>
      ))}
    </ul>
  );
}
