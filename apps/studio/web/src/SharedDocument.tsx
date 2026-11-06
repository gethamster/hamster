import { useEffect, useState } from "react";
import { MarkdownView } from "./MarkdownView";
import { request } from "./api";
import { displayTitle } from "./display-title.mjs";
import { PageShell } from "./components/PageShell";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { Button } from "./components/ui/button";
import { LoadingPulse } from "./components/LoadingPulse";

type SharedDocumentValue = {
  title: string;
  documentId: string;
  content: string;
  path: string;
  knowledgeRevision: string;
  permissions: { read: boolean };
};

/** A linked artifact is an OKF file at an exact revision; Studio only displays it. */
export function SharedDocument({ documentId }: { documentId: string }) {
  const [document, setDocument] = useState<SharedDocumentValue | null>(null);
  const [error, setError] = useState("");
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    setDocument(null);
    setError("");
    if (!/^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$/i.test(documentId)) {
      setError("This document link is invalid.");
      return () => controller.abort();
    }
    void request<SharedDocumentValue>(`/api/v1/artifacts/${encodeURIComponent(documentId)}`, { signal: controller.signal })
      .then(value => {
        if (controller.signal.aborted) return;
        if (!value.permissions?.read) throw new Error("Document access is unavailable.");
        setDocument(value);
      })
      .catch(failure => {
        if (!controller.signal.aborted) setError(failure instanceof Error ? failure.message : "Could not open this document.");
      });
    return () => controller.abort();
  }, [documentId, attempt]);

  return <div className="app-shell">
    <PageShell screenKey={`document:${documentId}`}>
      <PageContent className="artifact-document" spacing="responsive">
        {error ? <><p role="alert">{error}</p><Button variant="outline" onClick={() => setAttempt(value => value + 1)}>Try again</Button></> : document ? <div className="artifact-document-scroll">
          <PanelContentHeader title={displayTitle(document)} />
          <p className="artifact-source">{document.path} · revision {document.knowledgeRevision.slice(0, 8)}</p>
          <MarkdownView content={document.content} omitTitle={document.title ?? undefined} />
        </div> : <LoadingPulse label="Opening document…" />}
      </PageContent>
    </PageShell>
  </div>;
}
