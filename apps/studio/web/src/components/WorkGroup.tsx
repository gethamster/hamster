import type { ReactNode } from "react";
import "./work-group.css";

/** One group of the thread's work (Changes, Artifacts, Releases, Media, People): a quiet label over its rows, with
 * the group's one action at its end. `tone="release"` sets releases apart from what the thread produced. */
export function WorkGroup({ label, action, tone, children }: { label: string; action?: ReactNode; tone?: "release"; children: ReactNode }) {
  return <section className="work-group" data-tone={tone} aria-label={label}>
    <header className="work-group-head"><h3>{label}</h3>{action}</header>
    {children}
  </section>;
}
