import { useEffect, useState } from "react";
import { request } from "./api";
import type { DocumentView } from "./knowledge-types";

/** The knowledge read of a document a thread shows: its standing, who proposed it, who it waits
 * on and who it was shared with. `null` until it loads, or when it cannot be read: the view then
 * falls back to the file's own frontmatter. `reload` reads it again (after a share). */
export function useDocumentView(projectId: string | null | undefined, documentId: string, reload = 0) {
  const [view, setView] = useState<DocumentView | null>(null);
  useEffect(() => {
    if (!projectId) return;
    const controller = new AbortController();
    const path = `/api/v1/projects/${encodeURIComponent(projectId)}/knowledge/documents/${encodeURIComponent(documentId)}`;
    void request<DocumentView>(path, { signal: controller.signal })
      .then(found => { if (!controller.signal.aborted) setView(found); })
      .catch(() => { if (!controller.signal.aborted) setView(null); });
    return () => controller.abort();
  }, [projectId, documentId, reload]);
  return view;
}
