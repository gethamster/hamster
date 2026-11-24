import { useEffect, useRef, useState } from "react";
import { request } from "./api";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";

type Resolved = { anchor: string; resolution: "resolved" | "dangling" | "invalid" | "unknown"; repo?: string; commit?: string; detail?: string };
const LABEL: Record<Resolved["resolution"], string> = {
  resolved: "Found in code",
  dangling: "Not found at the latest scan",
  invalid: "Not a valid anchor",
  unknown: "Not scanned yet",
};

/** Whether each code anchor a term names still exists in the newest inventory. */
export function TermAnchors({ projectId, termId, active = true }: { projectId: string; termId: string; active?: boolean }) {
  const [anchors, setAnchors] = useState<Resolved[] | null>(null);
  const [error, setError] = useState("");
  const shown = useRef(anchors);
  shown.current = anchors;
  useEffect(() => {
    if (!active) return;
    const controller = new AbortController();
    void request<{ anchors: Resolved[] }>(`/api/v1/projects/${projectId}/vocabulary/terms/${termId}/anchors`, { signal: controller.signal })
      .then(value => { if (!controller.signal.aborted) { setAnchors(value.anchors); setError(""); } })
      .catch(failure => {
        if (controller.signal.aborted) return;
        const outcome = failedReadOutcome(failure, { shown: !!shown.current, started: false });
        if (outcome === "refused") { setAnchors(null); setError(userMessage(failure, "Anchors are unavailable. Refresh the page.")); }
        else if (outcome === "in-place") setError(userMessage(failure, "Anchors are unavailable. Refresh the page."));
      });
    return () => controller.abort();
  }, [projectId, termId, active]);
  if (error) return <p role="alert">{error}</p>;
  if (!anchors?.length) return null;
  return <section className="mt-0 mb-4" aria-label="Anchors">
    <h3 className="mt-0 mb-2 text-sm font-semibold">Anchors</h3>
    <ul role="list" className="m-0 pl-4 text-sm [&_code]:wrap-anywhere">{anchors.map(item => <li key={item.anchor} data-resolution={item.resolution}>
      <code className={item.resolution === "dangling" ? "line-through" : undefined}>{item.anchor}</code> <span className="muted-note">{LABEL[item.resolution]}{item.repo ? ` · ${item.repo}@${item.commit?.slice(0, 12)}` : ""}</span>
    </li>)}</ul>
  </section>;
}
