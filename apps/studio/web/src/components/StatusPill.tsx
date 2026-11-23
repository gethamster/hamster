import type { ReactNode } from "react";
import "./detail-row.css";

/** `tone` adds a small dot beside the words: `waiting` for work a person still has to move, `done` for work that
 * landed, `attention` for work that is stuck, `ended` for work that stopped without landing. The words always say
 * the state, so the dot never carries it alone. */
export type StatusTone = "waiting" | "done" | "attention" | "ended";
export function StatusPill({ children, tone }: { children: ReactNode; tone?: StatusTone }) {
  return <span className="status-pill" data-tone={tone}>{children}</span>;
}
