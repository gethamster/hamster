import { useEffect, useState } from "react";
import { ArtifactEditor, type ArtifactEditorValue } from "./ArtifactEditor";
import { request } from "./api";
import { useAuth } from "./auth/AuthBoundary";
import { PageShell } from "./components/PageShell";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { Button } from "./components/ui/button";

type SharedDocumentValue = ArtifactEditorValue & {
  title: string;
  documentId: string;
  permissions: { read: boolean; edit: boolean };
};

export function SharedDocument({ documentId }: { documentId: string }) {
  const { session } = useAuth();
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
    void request<SharedDocumentValue>(`/api/v1/documents/${encodeURIComponent(documentId)}`, { signal: controller.signal })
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
          <PanelContentHeader title={document.title} />
          <ArtifactEditor
            documentId={document.documentId}
            csrfToken={session.csrfToken}
            readOnly={!document.permissions.edit}
            body={document.body}
            document={document.document}
            onChange={() => {}}
          />
        </div> : <p role="status">Opening document…</p>}
      </PageContent>
    </PageShell>
  </div>;
}
