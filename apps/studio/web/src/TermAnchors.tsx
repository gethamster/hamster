import { useEffect, useState } from "react";
import { request } from "./api";

type Resolved = { anchor: string; resolution: "resolved" | "dangling" | "invalid" | "unknown"; repo?: string; commit?: string; detail?: string };
const LABEL: Record<Resolved["resolution"], string> = {
  resolved: "Found in code",
  dangling: "Not found at the latest scan",
  invalid: "Not a valid anchor",
  unknown: "Not scanned yet",
};

/** Whether each code anchor a term names still exists in the newest inventory. */
export function TermAnchors({ projectId, termId }: { projectId: string; termId: string }) {
  const [anchors, setAnchors] = useState<Resolved[] | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    const controller = new AbortController();
    void request<{ anchors: Resolved[] }>(`/api/v1/projects/${projectId}/vocabulary/terms/${termId}/anchors`, { signal: controller.signal })
      .then(value => setAnchors(value.anchors))
      .catch(failure => { if (!controller.signal.aborted) setError(failure instanceof Error ? failure.message : "Anchors are unavailable."); });
    return () => controller.abort();
  }, [projectId, termId]);
  if (error) return <p role="alert">{error}</p>;
  if (!anchors?.length) return null;
  return <section className="term-anchors" aria-label="Anchors">
    <h3>Anchors</h3>
    <ul role="list">{anchors.map(item => <li key={item.anchor} data-resolution={item.resolution}>
      <code>{item.anchor}</code> <span className="muted-note">{LABEL[item.resolution]}{item.repo ? ` · ${item.repo}@${item.commit?.slice(0, 12)}` : ""}</span>
    </li>)}</ul>
  </section>;
}
