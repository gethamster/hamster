import { CheckCheck } from "lucide-react";
import { cn } from "cn";
import type { Pickup } from "../thread-timeline.mjs";

/** When an agent picked a comment up, in the reader's own time, for the line's tooltip. */
function when(at: string): string {
  const date = new Date(at);
  return Number.isNaN(date.getTime()) ? "" : date.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

/** Under a comment or message: each agent that acted on it and who it acted for, as quiet lines
 * aligned with the bubble ("Picked up by Max's local session"). It says nothing about who read it. */
export function PickupNotes({ pickups, outgoing = false }: { pickups: Pickup[]; outgoing?: boolean }) {
  return (
    <ul
      aria-label="Picked up by agents"
      className={cn("chat-message-pickups flex max-w-full flex-col gap-0.5 px-3.5", outgoing && "items-end text-right")}
    >
      {pickups.map((pickup) => (
        <li
          key={pickup.entryId}
          className="max-w-full text-xs text-muted-foreground wrap-anywhere"
          title={when(pickup.at)}
        >
          <CheckCheck aria-hidden className="mr-1 inline size-3.5 align-text-bottom" />
          Picked up by <span className="font-medium text-foreground/80">{pickup.as}</span>
        </li>
      ))}
    </ul>
  );
}
