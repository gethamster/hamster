import { useCallback, useEffect, useId, useRef, useState } from "react";
import { CircleAlert, CircleCheck, CircleDashed, Hammer, Loader, RefreshCw, type LucideIcon } from "lucide-react";
import { useAuth } from "./auth/AuthBoundary";
import { ApiError, post, request } from "./api";
import { Badge } from "./components/ui/badge";
import { Button } from "./components/ui/button";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PillPicker } from "./components/PillPicker";
import { DividedList } from "./components/DividedList";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import {
  PROVIDER_LABEL, RUNTIME_LABEL, TRIGGER_LABEL, builderProblem, canRebuild, describeSnapshot, describeSources, nextPollDelay, pendingSince, rebuildMessage, relativeTime, runtimeDescription, shortCommit, shortDigest, shownRuntimes, withRequested,
  type SnapshotRecord, type SnapshotRuntime, type SnapshotState, type SourceContribution,
} from "./snapshot-state.mjs";
import { ProjectRecipes } from "./ProjectRecipes";
import { SnapshotLog } from "./SnapshotLog";
import type { LinkedRepository } from "./recipe-state.mjs";
import "./project-snapshots.css";

// `runtimes`: the runtimes this installation builds snapshots for; null until Studio learns them.
type Listing = { snapshots: SnapshotRecord[]; runtimes?: SnapshotRuntime[] | null; permissions?: { rebuild?: boolean } };
const base = (org: string, project: string) => `/api/v1/organizations/${org}/projects/${project}/snapshots`;

export function ProjectSnapshots({ orgId, projectId }: { orgId: string; projectId: string }) {
  const { session } = useAuth();
  const projects = session.projects.filter(project => project.orgId === orgId);
  const [selected, setSelected] = useState(projectId);
  const current = projects.find(project => project.id === selected) ?? projects[0];
  return <section className="grid gap-5" aria-label="Sandbox snapshot">
    <PanelContentHeader title="Sandbox snapshot" />
    {current ? <>
      <PillPicker ariaLabel="Project" variant="field" value={current.id} onChange={setSelected}
        options={projects.map(project => ({ value: project.id, label: project.name }))} />
      <Snapshots key={`${orgId}:${current.id}`} orgId={orgId} projectId={current.id} />
    </> : <p className="text-sm text-muted-foreground">Create a project to see its sandbox snapshot.</p>}
  </section>;
}

function Snapshots({ orgId, projectId }: { orgId: string; projectId: string }) {
  const { session } = useAuth();
  const [records, setRecords] = useState<SnapshotRecord[] | null>(null);
  const [reported, setReported] = useState<SnapshotRuntime[] | null>(null);
  // The linked repositories and their recipes; null until loaded, or when that read failed.
  const [linked, setLinked] = useState<LinkedRepository[] | null>(null);
  const [linkedError, setLinkedError] = useState("");
  const [permitted, setPermitted] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [asking, setAsking] = useState<SnapshotRuntime | null>(null);
  const [visible, setVisible] = useState(() => document.visibilityState !== "hidden");
  const [tick, setTick] = useState(0);
  const [stale, setStale] = useState(false);
  const mounted = useRef(true);
  // Bumped by each rebuild click: a refresh that began before it must not overwrite the optimistic state.
  const epoch = useRef(0);
  const refresh = useCallback(async (signal?: AbortSignal) => {
    const started = epoch.current;
    // Both reads at once: the repositories used to wait for the listing (a request waterfall).
    const [listing, repositories] = await Promise.all([
      request<Listing>(base(orgId, projectId), { signal }),
      request<{ repositories: LinkedRepository[] }>(`${base(orgId, projectId)}/repositories`, { signal })
        .then(read => ({ read }), (failure: Error) => ({ failure })),
    ]);
    if (!mounted.current || signal?.aborted) return;
    if ("read" in repositories) { setLinked(repositories.read.repositories); setLinkedError(""); }
    // A failed read keeps what was shown; the recipes section says so only when it has nothing.
    else setLinkedError(repositories.failure.message);
    if (started !== epoch.current) return;
    // "Rebuild requested" is news only until that build settles; the badge says the rest.
    if (!listing.snapshots.some(record => describeSnapshot(record).pending)) setNotice("");
    setRecords(listing.snapshots);
    setReported(listing.runtimes ?? null);
    setPermitted(listing.permissions?.rebuild === true);
  }, [orgId, projectId]);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    refresh(controller.signal).catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => { mounted.current = false; controller.abort(); };
  }, [refresh]);
  useEffect(() => {
    const change = () => setVisible(document.visibilityState !== "hidden");
    document.addEventListener("visibilitychange", change);
    return () => document.removeEventListener("visibilitychange", change);
  }, []);
  // Poll while a build is queued or running; stop when everything has settled or the tab is hidden.
  const delay = nextPollDelay(records, visible, linked);
  useEffect(() => {
    if (delay === null) return;
    const controller = new AbortController();
    // Reschedule whatever the outcome: a failed refresh must not end polling.
    const timer = setTimeout(() => {
      refresh(controller.signal)
        .then(() => { if (!controller.signal.aborted) setStale(false); })
        .catch(() => { if (!controller.signal.aborted) setStale(true); })
        .finally(() => { if (!controller.signal.aborted) setTick(count => count + 1); });
    }, delay);
    return () => { clearTimeout(timer); controller.abort(); };
  }, [delay, records, refresh, tick]);
  // Coming back to the tab shows the latest state at once.
  useEffect(() => { if (visible && records) refresh().catch(() => {}); }, [visible]); // eslint-disable-line react-hooks/exhaustive-deps

  async function rebuild(runtime: SnapshotRuntime) {
    if (asking || !records) return;
    epoch.current += 1;
    setAsking(runtime); setError(""); setNotice("");
    const before = records;
    setRecords(withRequested(before, runtime, projectId, session.user.id));
    try {
      await post(`${base(orgId, projectId)}/rebuild`, { runtime });
      if (mounted.current) setNotice(`Rebuild requested for ${RUNTIME_LABEL[runtime].toLowerCase()} threads.`);
    } catch (failure) {
      if (mounted.current) { setRecords(before); setError(rebuildMessage(failure as ApiError)); }
    } finally {
      if (mounted.current) setAsking(null);
      refresh().catch(() => {});
    }
  }

  if (!records) return error ? <p role="alert" className="text-sm text-destructive">{error}</p> : <p role="status" className="text-sm text-muted-foreground">Loading…</p>;
  const shown = shownRuntimes(records, reported);
  const failed = records.some(record => describeSnapshot(record).kind === "failed");
  // Nothing to build from: no Rebuild, and the page points at Source settings instead.
  const unlinked = linked !== null && linked.length === 0;
  return <div className="grid gap-5" aria-busy={asking !== null}>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {stale && <p role="status" className="text-sm text-muted-foreground">Couldn't refresh, retrying.</p>}
    {shown.map(runtime => <RuntimeSnapshot key={runtime} runtime={runtime} record={records.find(record => record.runtime === runtime)}
      description={runtimeDescription(runtime, shown)} canAsk={permitted && !unlinked} unlinked={unlinked} sourceHref={`#settings/projects/${projectId}/source`} busy={asking !== null} onRebuild={() => void rebuild(runtime)} />)}
    <ProjectRecipes orgId={orgId} projectId={projectId} records={records} linked={linked} error={linkedError} permitted={permitted} failed={failed}
      runtime={shown[0]} sourceHref={`#settings/projects/${projectId}/source`} onChanged={() => refresh().catch(() => {})} />
  </div>;
}

const BADGE: Record<SnapshotState["kind"], { label: string; icon: LucideIcon; variant: "secondary" | "outline" | "destructive" }> = {
  ready: { label: "Ready", icon: CircleCheck, variant: "secondary" },
  building: { label: "Building", icon: Loader, variant: "outline" },
  requested: { label: "Requested", icon: Loader, variant: "outline" },
  behind: { label: "Behind", icon: Loader, variant: "outline" },
  failed: { label: "Failed", icon: CircleAlert, variant: "destructive" },
  none: { label: "No snapshot", icon: CircleDashed, variant: "outline" },
};

function RuntimeSnapshot({ runtime, record, description, canAsk, unlinked, sourceHref, busy, onRebuild }: {
  runtime: SnapshotRuntime; record?: SnapshotRecord; description: string; canAsk: boolean; unlinked: boolean; sourceHref: string; busy: boolean; onRebuild: () => void;
}) {
  const state = describeSnapshot(record);
  const badge = BADGE[state.kind];
  const Icon = badge.icon;
  const label = RUNTIME_LABEL[runtime];
  const rebuildOffered = canAsk;
  return <SettingsSection label={`${label} threads`} description={description}>
    <DividedList as="div" card>
      <SettingsRow label={<span aria-live="polite"><Badge variant={badge.variant} className="snapshot-badge" data-state={state.kind}>
          <Icon aria-hidden="true" className={state.pending ? "snapshot-spin" : undefined} />{badge.label}</Badge></span>}
        description={<Summary state={state} unlinked={unlinked} sourceHref={sourceHref} />}
        control={rebuildOffered ? <Button variant="outline" size="sm" disabled={!canRebuild(canAsk, state) || busy} onClick={onRebuild}
          aria-label={`Rebuild ${label.toLowerCase()} snapshot`} title={state.pending ? "A build is already in progress" : undefined}>
          <RefreshCw size={14} aria-hidden="true" />Rebuild</Button> : undefined}>
        {state.kind === "none" ? (unlinked ? null : <Recipe />) : <>
          {state.current && <Details state={state} showBuild={state.kind === "ready"} />}
          <Sources state={state} />
          {state.build?.status === "failed" && state.build.logTail && <SnapshotLog label="Build log, last lines" text={state.build.logTail} />}
        </>}
      </SettingsRow>
    </DividedList>
  </SettingsSection>;
}

function Summary({ state, unlinked, sourceHref }: { state: SnapshotState; unlinked: boolean; sourceHref: string }) {
  const when = relativeTime(pendingSince(state));
  if (state.kind === "none" && unlinked) return <>This project has no linked repository, so there is nothing to build. <a className="underline underline-offset-4" href={sourceHref}>Link one in Source</a>; until then, new threads start on the plain thread image.</>;
  switch (state.kind) {
    case "ready": return <>New threads start with this project's toolchain and dependencies already downloaded.</>;
    case "building": return <>{state.current ? "Threads keep using the previous snapshot and download anything missing." : "Threads start on the plain thread image until the first snapshot is ready."} Building{when && ` since ${when}`}.</>;
    case "requested": return <>{state.current ? "Threads keep using the previous snapshot and download anything missing." : "Threads start on the plain thread image until the first snapshot is ready."} Waiting for a builder{when && `, requested ${when}`}.</>;
    case "behind": return <>{state.pending
      ? "A new thread image was released. Until the snapshot is rebuilt for it, new threads start on the plain thread image."
      : "The snapshot could not be rebuilt for the new thread image. New threads start on the plain thread image until a rebuild succeeds."}</>;
    case "failed": return <>{state.current ? "Threads use the last good snapshot." : "Threads start on the plain thread image."} {builderProblem(state.build?.logTail)
      ? "The builder had a problem, not the recipe: rebuild to try again."
      : "Fix the recipe on main, or rebuild to try again."}</>;
    default: return <>No <code>.system/sandbox.Containerfile</code> on main, so new threads start on the plain thread image.</>;
  }
}

function Details({ state, showBuild }: { state: SnapshotState; showBuild: boolean }) {
  const current = state.current!;
  // With per-repository sources, the repository list below says what each one contributed.
  const listed = (current.sources?.length ?? 0) > 0;
  const rows: [string, string][] = [
    [state.kind === "ready" ? "Built from" : "In use now", !listed && shortCommit(current.sourceCommit) ? `main @ ${shortCommit(current.sourceCommit)}` : ""],
    ["Thread image", shortDigest(current.baseImage)],
    ["Snapshot image", shortDigest(current.image)],
    ["Built", relativeTime(current.readyAt)],
    ...(showBuild && state.build?.trigger ? [["Last build", TRIGGER_LABEL[state.build.trigger] ?? ""] as [string, string]] : []),
  ];
  return <dl className="snapshot-details">{rows.filter(([, value]) => value).map(([name, value]) => <div key={name}><dt>{name}</dt><dd>{value}</dd></div>)}</dl>;
}

const contributed = (source: SourceContribution) => `${shortCommit(source.commit)} · ${source.recipe ? "recipe" : "no recipe, skipped"}`;

/** What each linked repository contributes to the snapshot: its commit and whether it has a recipe. */
function Sources({ state }: { state: SnapshotState }) {
  const labelId = useId();
  const rows = describeSources(state);
  if (rows.length === 0) return null;
  const latestLabel = state.build?.status === "failed" ? "Failed build" : "Next build";
  return <div className="snapshot-sources">
    <p className="snapshot-sources-label" id={labelId}>Repositories</p>
    <ul aria-labelledby={labelId}>
      {rows.map(row => <li key={row.repositoryId} aria-label={row.fullName}>
        <span className="snapshot-source-name">{row.fullName}<span className="snapshot-source-provider">{PROVIDER_LABEL[row.provider] ?? row.provider}</span></span>
        <dl className="snapshot-details">
          {row.current && <div><dt>{state.kind === "ready" ? "Built from" : "In use now"}</dt><dd>{contributed(row.current)}</dd></div>}
          {row.latest && (row.changed || !row.current) && <div><dt>{latestLabel}</dt><dd>{contributed(row.latest)}</dd></div>}
          {row.dropped && <div><dt>{latestLabel}</dt><dd>not used</dd></div>}
        </dl>
      </li>)}
    </ul>
  </div>;
}


function Recipe() {
  return <div className="snapshot-recipe"><p className="flex items-center gap-2"><Hammer size={14} aria-hidden="true" />A snapshot is built from a recipe in the project's main branch. The recipe must:</p>
    <ul>
      <li>start from the thread image: <code>ARG BASE</code> and <code>FROM ${"{BASE}"}</code></li>
      <li>install the toolchain the project needs</li>
      <li>fetch dependencies from the project's lockfiles</li>
      <li>optionally write <code>/etc/system/sandbox.env</code> with variables such as <code>CARGO_HOME</code> for coding sessions</li>
    </ul>
    <p>Each repository adds its own <code>.system/sandbox.Containerfile</code>: create one, upload a Dockerfile, or write it by hand under Recipes below.</p></div>;
}
