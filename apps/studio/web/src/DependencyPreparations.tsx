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
const ecosystems: Record<string, string> = { node: "Node.js", python: "Python", rust: "Rust", go: "Go" };
const platforms: Record<string, string> = { "linux/arm64": "Linux ARM64", "linux/amd64": "Linux x86-64" };
const preparationFailed = (item: Preparation) => (item.status.result?.outcome?.status ?? item.status.build?.state) === "failed";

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
        toastId: "preparation:retry", describe: failure => userMessage(failure, "Couldn’t request a dependency cache rebuild. Refresh the page."),
        onUncertain: message => setUncertain({ message, after: reads.current }),
        success: { id: "preparation:requested", message: () => "Dependency cache rebuild requested." },
      });
    } finally { setRetrying(false); }
  }
  const canRebuild = listing?.available && listing.permissions.retry && listing.preparations.some(preparationFailed);
  return <section className="grid gap-5" aria-label="Dependencies" aria-busy={retrying}>
    <PanelContentHeader title="Dependencies" actions={canRebuild && <Button variant="secondary" size="sm" disabled={retrying} onClick={retry}>{retrying ? "Requesting rebuild…" : "Rebuild dependency caches"}</Button>} />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {!listing && !error && <LoadingPulse label="Loading dependencies…" />}
    {listing && !listing.available && <SettingsStatus label="Dependency caches unavailable" description="Threads install dependencies normally." />}
    {listing?.available && listing.preparations.length === 0 && <SettingsStatus label="No dependency caches" description="Caches are prepared automatically for connected repositories with supported dependency files." />}
    {listing?.available && !!listing.preparations.length && <p className="text-sm text-muted-foreground">New threads reuse these caches to install dependencies faster.{canRebuild && " Rebuilding refreshes all dependency caches for this project."}</p>}
    {listing?.available && !!listing.preparations.length && <DividedList card>{listing.preparations.map(item => {
      const outcome = item.status.result?.outcome;
      const failed = preparationFailed(item);
      const label = outcome?.status === "succeeded" ? "Ready for new threads" : failed ? "Preparation failed. Threads install dependencies normally." : outcome?.status === "unsupported" ? "Not supported. Threads install dependencies normally." : item.status.build?.state === "queued" ? "Queued for preparation…" : "Preparing dependency cache…";
      return <DetailRow key={`${item.repositoryId}/${item.workspace}/${item.ecosystem}/${item.platform}`} icon={<Package size={16} />} title={`${ecosystems[item.ecosystem] ?? item.ecosystem} dependencies`} meta={`Folder: ${item.workspace === "." ? "Repository root" : item.workspace} · ${platforms[item.platform] ?? item.platform}`}>
        <p className="text-sm">{label}</p>
        {outcome?.reason && <p className="text-sm">{outcome.reason}</p>}
        {(item.status.logTail || outcome?.code) && <EvidenceDisclosure label={item.status.logTail ? "Preparation log" : "Preparation details"}>
          {outcome?.code && <p>Build stopped: {outcome.code.replaceAll("_", " ")}.</p>}
          {item.status.logTail && <pre className="max-h-64 overflow-auto whitespace-pre-wrap text-xs">{item.status.logTail}</pre>}
        </EvidenceDisclosure>}
      </DetailRow>;
    })}</DividedList>}
    {uncertain && <p className="uncertain-line text-sm text-destructive" role="alert">{uncertain.message}</p>}
  </section>;
}
