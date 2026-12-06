import { LifeBuoy } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import type { HelpState } from "../thread-timeline.mjs";

/**
 * Above a help entry's bubble: it is help for the thread's owner, waiting until their agent answers
 * it. It never holds a merge, publish or deploy, so it reads as information, not as a block.
 */
export function HelpLabel({ help }: { help: HelpState }) {
  const waiting = help.state === "waiting";
  return (
    <Badge variant={waiting ? "secondary" : "outline"} className="message-about max-w-full text-muted-foreground">
      <LifeBuoy aria-hidden="true" />
      <span>{waiting ? "Help · waiting for the owner" : "Help"}</span>
    </Badge>
  );
}

/** On the thread's header: how many help entries wait for the owner. Nothing shows when none wait. */
export function HelpWaiting({ count }: { count: number }) {
  if (count === 0) return null;
  return (
    <Badge variant="secondary" className="text-muted-foreground" title="Teammates added help the owner has not answered yet. It never holds a merge, publish or deploy.">
      <LifeBuoy aria-hidden="true" />
      {count === 1 ? "Help waiting" : `${count} help waiting`}
    </Badge>
  );
}
