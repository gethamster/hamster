import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { post, request } from "./api";
import { Button } from "./components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "./components/ui/collapsible";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { LoadingPulse } from "./components/LoadingPulse";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { runAction } from "./run-action";
import { DividedList } from "./components/DividedList";
import { DetailRow } from "./components/DetailRow";
import { EvidenceDialog } from "./components/EvidenceDialog";
import { SettingsNote, SettingsStatus } from "./components/SettingsSection";
import { ListToolbar } from "./components/ListToolbar";
import { SearchInput } from "./components/SearchInput";
import { StatusPill } from "./components/StatusPill";
import { Shimmer } from "./components/Shimmer";
import { ChevronRight, Package } from "lucide-react";
import { STATES, STATE_LABELS, countStates, ecosystemLabel, folderLabel, groupPreparations, platformLabel, preparationKey, preparationState,
  type Preparation, type PreparationGroup, type PreparationState } from "./dependency-groups";

type Listing = { preparations: Preparation[]; available: boolean; permissions: { retry: boolean } };
/** Above this many caches the page offers search and state filters. */
const FILTER_FROM = 8;
/** A repository shows this many caches until the person asks for the rest. */
const PAGE = 20;

/** Settings > Delivery > Dependencies: the project's dependency caches, grouped by repository. `tabs` are Delivery's. */
export function DependencyPreparations({ orgId, projectId, tabs }: { orgId: string; projectId: string; tabs?: ReactNode }) {
  const [listing, setListing] = useState<Listing | null>(null);
  const [error, setError] = useState("");
  const [retrying, setRetrying] = useState(false);
  const [search, setSearch] = useState("");
  const [state, setState] = useState<PreparationState | "all">("all");
  // A retry whose outcome is not known, said until a read issued after it (`after`, a count of reads issued) answers.
  const [uncertain, setUncertain] = useState<{ message: string; after: number } | null>(null);
  // Whether the latest re-read answered: a build shown as running moves only while it did.
  const [fresh, setFresh] = useState(true);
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
        if (!controller.signal.aborted) { setListing(next); setError(""); setFresh(true); setUncertain(current => current && issued > current.after ? null : current); }
      } catch (failure) {
        if (controller.signal.aborted) return;
        setFresh(false);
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
  const preparations = listing?.available ? listing.preparations : [];
  const counts = useMemo(() => countStates(preparations), [preparations]);
  const groups = useMemo(() => groupPreparations(preparations, state, search), [preparations, state, search]);
  const filtering = preparations.length > FILTER_FROM;
  const canRebuild = listing?.available && listing.permissions.retry && counts.failed > 0;
  return <section className="grid gap-5" aria-label="Dependencies" aria-busy={retrying}>
    {/* The header and the list's controls stay put; only the caches scroll. */}
    <div className="sticky top-0 z-10 grid bg-surface-control">
      <PanelContentHeader title="Delivery" tabs={tabs} actions={canRebuild && <Button variant="secondary" size="sm" disabled={retrying} onClick={retry}>{retrying ? "Requesting rebuild…" : "Rebuild caches"}</Button>} />
      {filtering && <div className="pt-4 pb-3 [&_.list-panel-toolbar]:mb-0">
        <ListToolbar search={<SearchInput label="Search dependencies" value={search} onChange={setSearch} />}
          tabs={{ ariaLabel: "Cache state", value: state, onChange: value => setState(value as PreparationState | "all"),
            items: [{ value: "all", label: `All ${preparations.length}` }, ...STATES.filter(key => counts[key] > 0 || state === key).map(key => ({ value: key, label: `${STATE_LABELS[key]} ${counts[key]}` }))] }} />
      </div>}
    </div>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {!listing && !error && <LoadingPulse label="Loading dependencies…" />}
    {listing && !listing.available && <SettingsStatus label="Dependency caches unavailable" description="Threads install dependencies normally." />}
    {listing?.available && preparations.length === 0 && <SettingsStatus label="No dependency caches" description="Caches are prepared automatically for connected repositories with supported dependency files." />}
    {!!preparations.length && <SettingsNote>New threads reuse these caches to install dependencies faster.{canRebuild && " Rebuilding refreshes all dependency caches for this project."}</SettingsNote>}
    {!!preparations.length && !groups.length && <SettingsStatus label="No matching dependency caches" description="Change the search or choose another state." />}
    {groups.length === 1 && !filtering ? <CacheList key={groups[0].id} group={groups[0]} fresh={fresh} />
      : !!groups.length && <div className="grid gap-1">
        {/* Several repositories start closed: their counts say where to look, and a state or search opens the matches. */}
        {groups.map(group => <RepositoryGroup key={`${group.id}:${state}:${!!search}`} group={group} fresh={fresh} openByDefault={groups.length === 1 || !!search || state !== "all"} />)}
      </div>}
    {uncertain && <p className="uncertain-line text-sm text-destructive" role="alert">{uncertain.message}</p>}
  </section>;
}

/** A cache whose build is running now: it moves only while the page's reads answer (`fresh`). */
const building = (item: Preparation, fresh: boolean) => fresh && preparationState(item) === "preparing" && item.status.build?.state === "running";

/** One repository's caches, with what needs a look counted on its row. */
function RepositoryGroup({ group, openByDefault, fresh }: { group: PreparationGroup; openByDefault: boolean; fresh: boolean }) {
  const [chosen, setChosen] = useState<boolean | null>(null);
  const open = chosen ?? openByDefault;
  const attention = STATES.filter(key => key !== "ready" && group.counts[key] > 0);
  return <Collapsible open={open} onOpenChange={setChosen} className="grid gap-2">
    <CollapsibleTrigger render={<Button variant="ghost" className="h-auto min-h-(--height-control) w-full min-w-0 flex-wrap justify-start gap-x-2 gap-y-1 px-(--card-inset) py-1 font-normal" />}>
      <ChevronRight aria-hidden="true" className={open ? "rotate-90 transition-transform" : "transition-transform"} />
      <span className="min-w-0 truncate font-medium" title={group.name}>{group.name}</span>
      <span className="text-sm text-muted-foreground tabular-nums">{group.items.length}</span>
      <span className="ml-auto flex min-w-0 flex-wrap justify-end gap-1 max-sm:ml-6 max-sm:basis-full max-sm:justify-start empty:hidden">
        {attention.map(key => <StatusPill key={key} tone={key === "failed" ? "attention" : key === "preparing" ? "waiting" : "ended"}
          working={key === "preparing" && group.items.some(item => building(item, fresh))}>{`${group.counts[key]} ${STATE_LABELS[key].toLowerCase()}`}</StatusPill>)}
      </span>
    </CollapsibleTrigger>
    <CollapsibleContent>{open && <CacheList group={group} fresh={fresh} />}</CollapsibleContent>
  </Collapsible>;
}

/** A repository's caches, the first page at once and the rest on request. */
function CacheList({ group, fresh }: { group: PreparationGroup; fresh: boolean }) {
  const [all, setAll] = useState(false);
  const shown = all ? group.items : group.items.slice(0, PAGE);
  return <div className="grid gap-2">
    <DividedList card aria-label={`${group.name} dependency caches`}>{shown.map(item => <CacheRow key={preparationKey(item)} item={item} fresh={fresh} />)}</DividedList>
    {shown.length < group.items.length && <Button variant="ghost" size="sm" className="justify-self-start" onClick={() => setAll(true)}>
      Show {group.items.length - shown.length} more
    </Button>}
  </div>;
}

function CacheRow({ item, fresh }: { item: Preparation; fresh: boolean }) {
  const outcome = item.status.result?.outcome;
  const state = preparationState(item);
  const label = state === "ready" ? "Ready for new threads" : state === "failed" ? "Preparation failed. Threads install dependencies normally."
    : state === "unsupported" ? "Not supported. Threads install dependencies normally." : item.status.build?.state === "queued" ? "Queued for preparation…" : "Preparing dependency cache…";
  return <DetailRow icon={<Package size={16} />} title={`${ecosystemLabel(item)} dependencies`} meta={`Folder: ${folderLabel(item)} · ${platformLabel(item)}`}>
    <p className="text-sm"><Shimmer active={building(item, fresh)}>{label}</Shimmer></p>
    {outcome?.reason && <p className="text-sm">{outcome.reason}</p>}
    {(item.status.logTail || outcome?.code) && <EvidenceDialog label={item.status.logTail ? "Preparation log" : "Preparation details"}>
      {outcome?.code && <p>Build stopped: {outcome.code.replaceAll("_", " ")}.</p>}
      {item.status.logTail && <pre className="whitespace-pre-wrap break-all text-xs">{item.status.logTail}</pre>}
    </EvidenceDialog>}
  </DetailRow>;
}
