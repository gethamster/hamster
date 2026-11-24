import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { FileText, GitPullRequest, Reply } from "lucide-react";
import type { MessageAbout } from "../thread-timeline.mjs";
import "./message-about.css";

const ICONS = { change: GitPullRequest, document: FileText, message: Reply };

/**
 * What a message is about, as a small outlined pill above its bubble and aligned with it: one
 * truncated line that links to the change or proposal, or goes to the message a reply answers.
 */
export function AboutPill({ about }: { about: MessageAbout }) {
  const Icon = ICONS[about.kind];
  const label = <><Icon size={12} aria-hidden="true" /><span className="message-about-text">{about.text}</span></>;
  if (about.href) return <a className="message-about" href={about.href} title={about.text}>{label}</a>;
  if (about.targetId) {
    const go = () => document.getElementById(about.targetId!)?.scrollIntoView({ behavior: "smooth", block: "center" });
    return <button type="button" className="message-about" onClick={go} title={about.text}>{label}</button>;
  }
  return <span className="message-about" title={about.text}>{label}</span>;
}

/** A long message clamped to a few lines, with Show more and Show less. */
export function ClampedText({ children }: { children: ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [long, setLong] = useState(false);
  useLayoutEffect(() => {
    const element = ref.current;
    if (element && !open) setLong(element.scrollHeight > element.clientHeight + 1);
  }, [children, open]);
  return <>
    <div ref={ref} className="message-clamp" data-open={open ? "true" : undefined}>{children}</div>
    {(long || open) && <button type="button" className="message-clamp-toggle" onClick={() => setOpen(!open)}>{open ? "Show less" : "Show more"}</button>}
  </>;
}
