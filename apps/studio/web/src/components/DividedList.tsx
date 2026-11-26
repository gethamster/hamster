import type { HTMLAttributes } from "react";
import { cn } from "cn";

/** Rows on hairlines between them. `card` puts the list in a bordered, filled card with inset rows, as on Settings
 * pages. */
export function DividedList({ as: Tag = "ul", divided = true, card = false, className = "", ...props }: HTMLAttributes<HTMLElement> & { as?: "ul" | "div"; divided?: boolean; card?: boolean }) {
  // Preflight's list-style: none makes WebKit drop list semantics; role="list" restores them.
  return <Tag role={Tag === "ul" ? "list" : undefined} {...props} className={cn(
    "m-0 list-none p-0",
    divided && "divided-list divide-y",
    card && "card-surface divided-list-card overflow-hidden rounded-panel border bg-surface-subtle empty:hidden [&>.detail-row]:min-h-(--card-row-min) [&>.detail-row]:px-(--card-inset) [&>.detail-row]:py-3 [&>.list-row]:px-(--card-inset)",
    className)} />;
}
