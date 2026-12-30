import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { FileText, GitPullRequest, Reply } from "lucide-react";
import { cn } from "cn";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import type { MessageAbout } from "../thread-timeline.mjs";

const ICONS = { change: GitPullRequest, document: FileText, message: Reply };

/**
 * What a message is about, as a small outlined pill between its label and its bubble, on the bubble's side:
 * one truncated line that links to the change or proposal, or goes to the message a reply answers.
 */
export function AboutPill({ about, onOpenArtifact }: { about: MessageAbout; onOpenArtifact?: (id: string) => void }) {
  const Icon = ICONS[about.kind];
  const pill = "message-about max-w-full text-muted-foreground sm:max-w-sm";
  const label = <><Icon aria-hidden="true" /><span className="min-w-0 truncate">{about.text}</span></>;
  // A document on this thread opens in its side panel; one elsewhere opens by its link.
  if (about.artifactId && onOpenArtifact) {
    return <Badge variant="outline" className={pill} title={about.text} render={<button type="button" onClick={() => onOpenArtifact(about.artifactId!)} />}>{label}</Badge>;
  }
  if (about.href) {
    return <Badge variant="outline" className={pill} title={about.text} render={<a href={about.href} />}>{label}</Badge>;
  }
  if (about.targetId) {
    const go = () => document.getElementById(about.targetId!)?.scrollIntoView({ behavior: "smooth", block: "center" });
    return <Badge variant="outline" className={pill} title={about.text} render={<button type="button" onClick={go} />}>{label}</Badge>;
  }
  return <Badge variant="outline" className={pill} title={about.text}>{label}</Badge>;
}

/** Long text clamped to six lines (or one, for a row's description), with Show more and Show less. */
export function ClampedText({ children, lines = 6 }: { children: ReactNode; lines?: 1 | 6 }) {
  const ref = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [long, setLong] = useState(false);
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element || open) return;
    // Text in a hidden view has no height until the view opens, so it is measured again when its size changes.
    const measure = () => setLong(element.scrollHeight > element.clientHeight + 1);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, [children, open]);
  return <>
    <div ref={ref} className={cn("message-clamp", !open && (lines === 1 ? "line-clamp-1" : "line-clamp-6"))}>{children}</div>
    {(long || open) && <Button type="button" variant="link" size="xs" className="message-clamp-toggle mt-1 h-auto px-0 text-muted-foreground"
      onClick={() => setOpen(!open)}>{open ? "Show less" : "Show more"}</Button>}
  </>;
}
