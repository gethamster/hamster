import type { ReactNode } from "react";
import { cn } from "cn";

/**
 * The working shimmer: a narrow band fades the words as it sweeps across them while the work they name is still moving.
 * The band is the text's own colour, faded, so it reads the same on the page, a card or a pill, in light and dark.
 * Turned off it is the same span with plain text, so stopping never remounts what it wraps. The words always say the
 * state, so the motion never carries it alone, and under reduced motion the text stays still.
 */
export function Shimmer({ active = true, className, children }: { active?: boolean; className?: string; children: ReactNode }) {
  return <span data-shimmer={active ? "" : undefined} className={cn(active && "shimmer shimmer-color-[currentColor]/25 shimmer-spread-5 shimmer-angle-0", className)}>{children}</span>;
}
