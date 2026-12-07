import { Hand } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import type { RemainingItem } from "../thread-timeline.mjs";

/**
 * Above a claim's bubble: which item of the thread's remaining work its author took. A claim says
 * who is on an item; it blocks nothing.
 */
export function ClaimLabel({ item }: { item: string }) {
  return (
    <Badge variant="outline" className="message-about max-w-full text-muted-foreground">
      <Hand aria-hidden="true" />
      <span className="truncate">Claimed: {item}</span>
    </Badge>
  );
}

/**
 * Under the thread's title: what its owner says is still coming, as a short list, with who claimed
 * each item. Anyone can claim one from their agent. Nothing shows on a thread without a list.
 */
export function RemainingWork({ items }: { items: RemainingItem[] }) {
  if (items.length === 0) return null;
  return (
    <section className="mb-3 text-sm" aria-label="Work still coming on this thread">
      <h3 className="mb-1 text-xs font-medium text-muted-foreground">Still coming</h3>
      <ul className="flex flex-col gap-1">
        {items.map((item) => (
          <li key={item.item} className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span className="min-w-0">{item.text}</span>
            {item.claimedBy
              ? <Badge variant="secondary" className="text-muted-foreground"><Hand aria-hidden="true" />{item.claimedBy}</Badge>
              : <Badge variant="outline" className="text-muted-foreground">Open</Badge>}
            {item.change?.title ? <span className="min-w-0 truncate text-xs text-muted-foreground">Change: {item.change.title}</span> : null}
          </li>
        ))}
      </ul>
    </section>
  );
}
