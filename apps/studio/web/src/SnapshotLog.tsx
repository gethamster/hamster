import { useId, useLayoutEffect, useRef } from "react";

// Docker prints colored warnings even with --progress=plain; a <pre> shows the codes as "[33m".
// eslint-disable-next-line no-control-regex
const withoutColors = (text: string) => text.replace(/\x1b\[[0-9;]*m/g, "");

/** A build or trial log tail. The error is at the end, so it opens scrolled to the last lines. */
export function SnapshotLog({ label, text }: { label: string; text: string }) {
  const labelId = useId();
  const log = useRef<HTMLPreElement>(null);
  useLayoutEffect(() => { if (log.current) log.current.scrollTop = log.current.scrollHeight; }, [text]);
  // A focusable region so keyboard users can scroll the log; it wraps and scrolls inside itself.
  return <div className="snapshot-log-wrap"><p className="snapshot-log-label" id={labelId}>{label}</p>
    <pre ref={log} className="snapshot-log" tabIndex={0} role="region" aria-labelledby={labelId}>{withoutColors(text)}</pre></div>;
}
