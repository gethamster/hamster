import { cn } from "cn";
import { LoadingPulseMark } from "./LoadingPulse";
import { StatusRegion } from "./StatusRegion";

export function ThreadActivityIndicator({ animate, label, labelVisibility = "visible", surface = "conversation", className }: {
  animate: boolean;
  label: string;
  labelVisibility?: "visible" | "sr-only";
  surface?: "conversation" | "summary" | "list" | "chief" | "chief-response";
  className?: string;
}) {
  return <span data-thread-activity={surface} className={cn("inline-flex items-center gap-2 text-sm text-muted-foreground", className)}>
    {animate && <LoadingPulseMark inline data-thread-activity-mark />}
    <StatusRegion inline aria-live="polite" className={labelVisibility === "sr-only" ? "sr-only" : undefined}>{label}</StatusRegion>
  </span>;
}
