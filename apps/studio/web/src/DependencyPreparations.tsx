import { useEffect, useRef, useState } from "react";
import { post, request } from "./api";
import { Button } from "./components/ui/button";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { LoadingPulse } from "./components/LoadingPulse";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { runAction } from "./run-action";
import { DividedList } from "./components/DividedList";
import { DetailRow } from "./components/DetailRow";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { SettingsStatus } from "./components/SettingsSection";
import { Package } from "lucide-react";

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
    <PanelContentHeader title="Dependencies" actions={listing?.permissions.retry && listing.preparations.length > 0 && <Button variant="secondary" size="sm" disabled={retrying} onClick={retry}>{retrying ? "Requesting…" : "Retry preparation"}</Button>} />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {!listing && !error && <LoadingPulse label="Loading dependencies…" />}
    {listing && !listing.available && <SettingsStatus label="Preparation unavailable" description="Threads install dependencies normally." />}
    {listing?.available && listing.preparations.length === 0 && <SettingsStatus label="No dependencies to prepare" description="Link a repository with supported dependency files." />}
    {!!listing?.preparations.length && <DividedList card>{listing.preparations.map(item => {
      const outcome = item.status.result?.outcome;
      const label = outcome?.status === "succeeded" ? "Ready for new threads" : outcome?.status === "failed" ? "Preparation failed — installing normally" : outcome?.status === "unsupported" ? "Installing normally" : "Preparing…";
      return <DetailRow key={`${item.repositoryId}/${item.workspace}/${item.ecosystem}/${item.platform}`} icon={<Package size={16} />} title={item.workspace === "." ? "Repository root" : item.workspace} meta={`${item.ecosystem} · ${item.platform} · ${label}`}>
        {outcome?.reason && <p className="text-sm">{outcome.reason}</p>}
        {outcome?.code && <p className="text-sm">Build stopped: {outcome.code.replaceAll("_", " ")}. Check the dependency inputs and retry preparation.</p>}
        {item.status.logTail && <EvidenceDisclosure label="Build details"><pre className="max-h-64 overflow-auto whitespace-pre-wrap text-xs">{item.status.logTail}</pre></EvidenceDisclosure>}
      </DetailRow>;
    })}</DividedList>}
    {uncertain && <p className="uncertain-line text-sm text-destructive" role="alert">{uncertain.message}</p>}
  </section>;
}
