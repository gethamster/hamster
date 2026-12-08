import { useEffect, useState } from "react";

const DEFAULT_WORKING_LABEL = "Working on it…";

/** Elapsed time after which Chief's working indicator reassures the person that work continues. */
export const CHIEF_SLOW_NOTICE_MS = 15_000;

/** Format elapsed milliseconds as compact human time (`15s`, `1m`, `1m 12s`). */
export function formatElapsed(elapsedMs: number): string {
  const totalSeconds = Math.max(0, Math.floor(elapsedMs / 1000));
  if (totalSeconds < 60) return `${totalSeconds}s`;
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return seconds === 0 ? `${minutes}m` : `${minutes}m ${seconds}s`;
}

/** Combine the current step label with an elapsed-time notice once a turn runs past 15 s. */
export function formatChiefProgressLabel(baseLabel: string, elapsedMs: number): string {
  const label = baseLabel || DEFAULT_WORKING_LABEL;
  if (elapsedMs < CHIEF_SLOW_NOTICE_MS) return label;
  const elapsed = formatElapsed(elapsedMs);
  if (label === DEFAULT_WORKING_LABEL) {
    return `Taking longer than usual (${elapsed})…`;
  }
  const stem = label.replace(/…$/, "");
  return `${stem} — taking longer than usual (${elapsed})…`;
}

/** Live progress label for Chief's working indicator; ticks once a second while working. */
export function useChiefProgressLabel(working: boolean, baseLabel: string): string {
  const [startedAt, setStartedAt] = useState<number | null>(() => (working ? Date.now() : null));
  const [now, setNow] = useState<number>(() => Date.now());

  useEffect(() => {
    if (!working) {
      setStartedAt(null);
      return;
    }
    const start = Date.now();
    setStartedAt(start);
    setNow(start);
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [working]);

  if (!working || startedAt === null) return baseLabel;
  return formatChiefProgressLabel(baseLabel, Math.max(0, now - startedAt));
}
