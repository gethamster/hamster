import { useEffect, useRef, useState } from "react";
import { post, request } from "./api";
import { Button } from "./components/ui/button";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { LoadingPulse } from "./components/LoadingPulse";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { runAction } from "./run-action";
import "./uncertain-line.css";

type Preparation = {
  repositoryId: string;
  workspace: string;
  ecosystem: string;
  platform: string;
  buildId: string;
  status: { logTail?: string; build?: { state?: string }; result?: { outcome?: { status?: string; reason?: string; code?: string } } };
};
type Listing = { preparations: Preparation[]; available: boolean; permissions: { retry: boolean } };

export function DependencyPreparations({ orgId, projectId }: { orgId: string; projectId: string }) {
  const [listing, setListing] = useState<Listing | null>(null);
  const [error, setError] = useState("");
  const [retrying, setRetrying] = useState(false);
  // A retry whose outcome is not known, said until a read issued after it (`after`, a count of reads issued) answers.
  const [uncertain, setUncertain] = useState<{ message: string; after: number } | null>(null);
  const reads = useRef(0);
  const base = `/api/v1/organizations/${orgId}/projects/${projectId}/dependency-preparations`;
  // A ref, because the poll closure outlives this render.
  const shown = useRef(listing); shown.current = listing;
  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    const refresh = async () => {
      try {
        const issued = ++reads.current;
        const next = await request<Listing>(base, { signal: controller.signal });
        if (!controller.signal.aborted) { setListing(next); setError(""); setUncertain(current => current && issued > current.after ? null : current); }
      } catch (failure) {
        if (controller.signal.aborted) return;
        const outcome = failedReadOutcome(failure, { shown: !!shown.current, started: false });
        if (outcome === "refused") { setListing(null); setError(userMessage(failure, "Couldn’t load preparation status. Refresh the page.")); }
        else if (outcome === "in-place") setError(userMessage(failure, "Couldn’t load preparation status. Refresh the page."));
      } finally {
        if (!controller.signal.aborted) timer = setTimeout(refresh, 5000);
      }
    };
    void refresh();
    return () => { controller.abort(); clearTimeout(timer); };
  }, [base]);
  async function retry() {
    setRetrying(true);
    setUncertain(null);
    try {
      await runAction(() => post(`${base}/retry`, {}), {
        toastId: "preparation:retry", describe: failure => userMessage(failure, "Couldn’t retry preparation. Refresh the page."),
        onUncertain: message => setUncertain({ message, after: reads.current }),
        success: { id: "preparation:requested", message: () => "Preparation requested." },
      });
    } finally { setRetrying(false); }
  }
  return <section className="grid gap-5" aria-label="Dependencies">
    <PanelContentHeader title="Dependencies" />
    <p className="text-sm text-muted-foreground">Dependencies are prepared automatically for new threads. Threads can install normally while preparation runs.</p>
    {error && <p role="alert">{error}</p>}
    {!listing && !error && <LoadingPulse label="Loading dependencies…" />}
    {listing && !listing.available && <p>Preparation is unavailable. Threads install dependencies normally.</p>}
    {listing?.available && listing.preparations.length === 0 && <p>Waiting for a linked repository with supported dependency files.</p>}
    {listing?.preparations.map(item => {
      const outcome = item.status.result?.outcome;
      const label = outcome?.status === "succeeded" ? "Ready for new threads" : outcome?.status === "failed" ? "Preparation failed — installing normally" : outcome?.status === "unsupported" ? "Installing normally" : "Preparing…";
      return <div key={`${item.repositoryId}/${item.workspace}/${item.ecosystem}/${item.platform}`} className="grid gap-1 border-b pb-3">
        <p>{item.workspace === "." ? "Repository root" : item.workspace} · {item.ecosystem} · {item.platform}</p>
        <p className="text-sm text-muted-foreground">{label}</p>
        {outcome?.reason && <p className="text-sm">{outcome.reason}</p>}
        {outcome?.code && <p className="text-sm">Build stopped: {outcome.code.replaceAll("_", " ")}. Check the dependency inputs and retry preparation.</p>}
        {item.status.logTail && <details><summary className="cursor-pointer text-sm">Build details</summary><pre className="mt-2 max-h-64 overflow-auto whitespace-pre-wrap text-xs">{item.status.logTail}</pre></details>}
      </div>;
    })}
    {listing?.permissions.retry && listing.preparations.length > 0 && <Button disabled={retrying} onClick={retry}>{retrying ? "Requesting…" : "Retry preparation"}</Button>}
    {uncertain && <p className="uncertain-line" role="alert">{uncertain.message}</p>}
  </section>;
}
