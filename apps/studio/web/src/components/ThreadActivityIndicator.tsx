import { cn } from "cn";
import { LoadingPulseMark } from "./LoadingPulse";
import { StatusRegion } from "./StatusRegion";

/**
 * A thread's activity: an animated mark while it moves, and its label. An empty label (no activity
 * to report) renders nothing. The mark's space is reserved while still, so the label keeps exactly
 * the same position when the work starts or stops moving. Only a single status the person is
 * following (the open thread, Chief's own response) is a live region; list rows and Chief's thread
 * references are plain text, so one refresh never announces every row at once.
 */
export function ThreadActivityIndicator({ animate, label, labelVisibility = "visible", surface = "conversation", className }: {
  animate: boolean;
  label: string;
  labelVisibility?: "visible" | "sr-only";
  surface?: "conversation" | "list" | "chief" | "chief-response";
  className?: string;
}) {
  if (!label) return null;
  const live = surface === "conversation" || surface === "chief-response";
  const hidden = labelVisibility === "sr-only" ? "sr-only" : undefined;
  return <span data-thread-activity={surface} className={cn("inline-flex items-center gap-2 text-sm text-muted-foreground", className)}>
    {animate
      ? <LoadingPulseMark inline data-thread-activity-mark />
      // The same mark, invisible and still, so the label keeps its box and baseline exactly.
      : <LoadingPulseMark inline className="invisible animate-none" />}
    {live
      ? <StatusRegion inline aria-live="polite" className={hidden}>{label}</StatusRegion>
      : <span className={hidden}>{label}</span>}
  </span>;
}
