import type { ComponentProps } from "react";
import { cn } from "cn";
import { HamsterLogo } from "./HamsterLogo";
import { StatusRegion } from "./StatusRegion";

export function LoadingPulseMark({ inline = false, className, ...props }: ComponentProps<"span"> & { inline?: boolean }) {
  return <span {...props} aria-hidden="true" className={cn(
    "flex shrink-0 items-center justify-center animate-pulse motion-reduce:animate-none",
    inline ? "size-4 text-muted-foreground" : "size-10 text-muted-foreground/40",
    className,
  )}>
    <HamsterLogo size={inline ? 14 : 20} />
  </span>;
}

/**
 * A page's or region's cold load: the Hamster mark, pulsing (static under reduced motion).
 * It fills and centres in a flex parent. `label` is what screen readers hear.
 * Action and inline busy states keep their own text.
 */
export function LoadingPulse({ label }: { label: string }) {
  return <div className="flex flex-1 items-center justify-center py-12">
    <LoadingPulseMark />
    <StatusRegion className="sr-only">{label}</StatusRegion>
  </div>;
}
