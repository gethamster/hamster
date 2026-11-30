import { useEffect, useState } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { X } from "lucide-react";
import { isTransientError, operationId, post, request } from "./api";
import { KnowledgeDocument } from "./KnowledgeDocument";
import type { DocumentView } from "./knowledge-types";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { withinTextLimit } from "./text-limit.mjs";
import { decidedFacts } from "./knowledge.mjs";
import { awaitsDecision, DECISION_REFRESH_MS } from "./decision-freshness.mjs";
import { LoadingPulse } from "./components/LoadingPulse";
import { Button } from "./components/ui/button";
import { toast } from "./components/ui/sonner";

/** A thread opens the same authorized document and complete editor used by Knowledge. */
export function ThreadKnowledgeDocument({ projectId, orgId, documentId, currentUserId, currentThreadId, onOpen, onClose }: {
  projectId: string;
  orgId: string;
  documentId: string;
  currentUserId: string;
  currentThreadId?: string;
  onOpen: (id: string) => void;
  onClose: () => void;
}) {
  const [client] = useState(() => new QueryClient({ defaultOptions: { queries: {
    retry: (attempt, failure) => attempt < 1 && isTransientError(failure),
  } } }));
  useEffect(() => {
    const clear = () => client.clear();
    window.addEventListener("studio-session-expired", clear);
    return () => { window.removeEventListener("studio-session-expired", clear); client.clear(); };
  }, [client]);
  const [view, setView] = useState<DocumentView | null>(null);
  const [error, setError] = useState("");
  const [reload, setReload] = useState(0);
  const [rationale, setRationale] = useState("");
  const [decisionError, setDecisionError] = useState("");
  const [pending, setPending] = useState(false);
  const path = `/api/v1/projects/${encodeURIComponent(projectId)}/knowledge/documents/${encodeURIComponent(documentId)}`;
  useEffect(() => {
    const controller = new AbortController();
    void request<DocumentView>(path, { signal: controller.signal }).then(found => {
      if (!controller.signal.aborted) { setView(found); setError(""); }
    }).catch(failure => {
      if (controller.signal.aborted) return;
      const message = userMessage(failure, "The document is unavailable. Refresh the page.");
      const outcome = failedReadOutcome(failure, { shown: !!view, started: !!view });
      if (outcome === "refused" || !view) { setView(null); setError(message); }
      else if (outcome === "toast") toast.warning("Changes saved, but the latest document could not be loaded. Refresh to see it.", { id: "knowledge:reload", description: message });
    });
    return () => controller.abort();
  }, [path, reload]);
  // While it waits for a decision, read the document again on focus and every few seconds, so a decision or revision
  // by someone else shows. A failed quiet read keeps what is on screen.
  const waiting = awaitsDecision(view);
  useEffect(() => {
    if (!waiting) return;
    const controller = new AbortController();
    const quiet = () => {
      if (document.hidden) return;
      void request<DocumentView>(path, { signal: controller.signal }).then(found => { if (!controller.signal.aborted) setView(found); }).catch(() => {});
    };
    const timer = setInterval(quiet, DECISION_REFRESH_MS);
    window.addEventListener("focus", quiet);
    return () => { controller.abort(); clearInterval(timer); window.removeEventListener("focus", quiet); };
  }, [path, waiting]);
  async function decide(action: "accept" | "reject" | "retire", file?: string) {
    if (!view || pending) return;
    if (!withinTextLimit(rationale)) { setDecisionError("Keep the reason to 4,000 bytes or fewer."); return; }
    setPending(true); setDecisionError("");
    try {
      const decided = await post<{ revision: string | null; action?: string }>(`/api/v1/projects/${encodeURIComponent(projectId)}/knowledge/decisions`, {
        operationId: operationId(), fileId: file ?? view.document.id, revision: view.revision, action, rationale,
      });
      setRationale("");
      const revision = decided.revision ?? view.revision;
      if (!file) setView({ ...view, revision, head: revision, document: { ...view.document, revision, ...decidedFacts(decided.action ?? action) } });
      setReload(value => value + 1);
    } catch (failure) {
      if ((failure as { status?: number })?.status !== 409) { setDecisionError(userMessage(failure, "The decision was not recorded. Refresh the page.")); return; }
      // Someone else decided or changed it first: show the latest. The page says what changed, and the reason stays.
      await request<DocumentView>(path).then(setView).catch(() => setDecisionError("The decision was not recorded. Refresh the page."));
    }
    finally { setPending(false); }
  }
  return <QueryClientProvider client={client}>{view ? <KnowledgeDocument key={documentId} view={view} projectId={projectId} orgId={orgId} currentUserId={currentUserId} currentThreadId={currentThreadId}
    onClose={onClose} onShared={() => setReload(value => value + 1)} onSaved={setView}
    rationale={rationale} setRationale={setRationale} decisionError={decisionError} pending={pending} open={onOpen} decide={decide} />
    : <section className="flex min-h-0 flex-1 flex-col gap-4">
      <div className="flex justify-end"><Button variant="ghost" size="icon-sm" aria-label="Close knowledge" onClick={onClose}><X size={16} /></Button></div>
      {error ? <div className="grid gap-3"><p role="alert">{error}</p><Button variant="outline" className="justify-self-start" onClick={() => setReload(value => value + 1)}>Retry</Button></div>
        : <LoadingPulse label="Loading document…" />}
    </section>}</QueryClientProvider>;
}
