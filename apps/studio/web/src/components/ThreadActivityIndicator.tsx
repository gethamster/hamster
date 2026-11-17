import { useLayoutEffect, useRef, useState } from "react";
import { ChevronDown } from "lucide-react";
import { cn } from "cn";
import { LoadingPulseMark } from "./LoadingPulse";
import { StatusRegion } from "./StatusRegion";

/**
 * A thread's activity: an animated mark while it moves, and its label. An empty label (no activity
 * to report) renders nothing. The mark's space is reserved while still, so the label keeps exactly
 * the same position when the work starts or stops moving. Only a single status the person is
 * following (the open thread, Chief's own response) is a live region; list rows and Chief's thread
 * references are plain text, so one refresh never announces every row at once. In the open thread a
 * long label (a delivery summary) shows one line in a tab on top of the composer, with a chevron at the row end to show all of it.
 */
export function ThreadActivityIndicator({ animate, label, labelVisibility = "visible", surface = "conversation", className }: {
  animate: boolean;
  label: string;
  labelVisibility?: "visible" | "sr-only";
  surface?: "conversation" | "list" | "chief" | "chief-response";
  className?: string;
}) {
  const collapsible = surface === "conversation" && labelVisibility === "visible";
  const [expanded, setExpanded] = useState(false);
  const [overflows, setOverflows] = useState(false);
  const textRef = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const element = textRef.current;
    // Measure only while collapsed: the expanded label never overflows, and the chevron must stay.
    if (!collapsible || expanded || !element) return;
    const measure = () => setOverflows(element.scrollWidth > element.clientWidth);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, [collapsible, expanded, label]);
  if (!label) return null;
  const live = surface === "conversation" || surface === "chief-response";
  const hidden = labelVisibility === "sr-only" ? "sr-only" : undefined;
  const toggle = collapsible && (overflows || expanded);
  const text = live
    ? <StatusRegion inline aria-live="polite" className={hidden}>{label}</StatusRegion>
    : <span className={hidden}>{label}</span>;
  // In the open thread the status is a tab on the composer (chat.css: thread-activity-tab).
  return <span data-thread-activity={surface} className={cn("max-w-full gap-2 text-sm text-muted-foreground", collapsible ? "thread-activity-tab flex" : "inline-flex", expanded ? "items-start" : "items-center", className)}>
    {animate
      ? <LoadingPulseMark inline data-thread-activity-mark />
      // The same mark, invisible and still, so the label keeps its box and baseline exactly. The
      // outlined box keeps equal insets instead, so its label moves over when work starts.
      : !collapsible && <LoadingPulseMark inline className="invisible animate-none" />}
    {collapsible
      ? <span ref={textRef} className={cn("block min-w-0", !expanded && "truncate")}>{text}</span>
      : text}
    {toggle && <button
      type="button"
      aria-expanded={expanded}
      aria-label={expanded ? "Show less" : "Show all"}
      title={expanded ? "Show less" : "Show all"}
      onClick={() => setExpanded(value => !value)}
      className="inline-flex h-5 w-4 shrink-0 items-center justify-center rounded-full hover:text-foreground"
    >
      <ChevronDown size={14} aria-hidden="true" className={cn("transition-transform", expanded && "rotate-180")} />
    </button>}
  </span>;
}
