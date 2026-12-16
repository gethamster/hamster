import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Check, Circle, X } from 'lucide-react';
import { ApiError, request } from './api';
import { useAuth } from './auth/AuthBoundary';
import type { ProjectSettingsProps } from './components/ProjectSettings';
import { Button } from './components/ui/button';
import { ListPanel } from './components/ListPanel';
import { PageTabs } from './components/PageTabs';
import { ChangeCollection } from './ChangeCollection';
import { ChangeReviewActions, ChangeReviewFacts, ChangeReviewHeader } from './ChangeReviewHeader';
import { Panel, ReorderablePanels, useStackedPanes } from './components/ReorderablePanels';
import { WorkDrawer } from './components/WorkDrawer';
import { DocumentPaneToolbar } from './components/DocumentPaneToolbar';
import { EmptyList } from './components/EmptyList';
import { ConfirmInline } from './components/ConfirmInline';
import { ImportedSourceReview } from './ImportedSourceReview';
import { LoadingPulse } from './components/LoadingPulse';
import { StatusRegion } from './components/StatusRegion';
import { ReleaseBuilds } from './ReleaseBuilds';
import { ReleaseDiff } from './ReleaseDiff';
import { EvidenceSection } from './EvidenceSection';
import { EvidenceCheckNotice } from './EvidenceCheckNotice';
import { changeTarget } from './evidence.mjs';
import { SystemReleaseTracks } from './SystemReleaseTracks';
import { PRODUCT_NAME } from './product-name.mjs';
import { changeAction, changeProject, loadChange, loadChanges, loadRecordedChanges, mergeNote, navigateReleases, releaseLocation, type ReleaseChange } from './release-changes';
import { releasesRoute } from './managed-releases';
import { effectiveHash, subscribeNavigation } from './navigation.mjs';
import { ReleaseNotice } from './release-parts';
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';
import { runAction } from './run-action';
import { releasesChangeDetailKey, releasesChangesKey, releasesSourceProviderKey } from './workspace-query-keys.mjs';
import { applyOptimisticChangeAction } from './optimistic-ui.mjs';

const reloadAfter = {
  review: 'Accepted, but the latest changes could not be loaded. Refresh to see them.',
  approve: 'Approved and merged, but the latest changes could not be loaded. Refresh to see them.',
  reject: 'Rejected, but the latest changes could not be loaded. Refresh to see them.',
};
type ChangeAction = keyof typeof reloadAfter;

export function ManagedReleases(props: ProjectSettingsProps & { active?: boolean }) {
  const { session } = useAuth();
  const active = props.active ?? true;
  const [location, setLocation] = useState(releaseLocation);
  const stacked = useStackedPanes();
  const [reviewHost, setReviewHost] = useState<HTMLDivElement | null>(null);
  const returnChange = useRef<string | null>(location.change);
  if (location.change) returnChange.current = location.change;
  useEffect(() => {
    if (!active) return;
    const update = () => { if (releasesRoute(effectiveHash())) setLocation(releaseLocation()); };
    update();
    return subscribeNavigation(update);
  }, [active]);
  const project = session.projects.find(value => value.id === props.projectId && value.orgId === props.orgId);
  const allowed = session.organizations.find(value => value.id === props.orgId)?.canManageOrganization;
  const reviewing = active && !!project && !!(allowed || project.canReadGit) && location.view === 'changes' && (!!location.change || location.imported);
  const close = () => navigateReleases(project?.id ?? null, { change: null, file: null, imported: false });
  return <><ReorderablePanels hidden={!active} scope={`releases:${props.orgId}:${project?.id ?? 'none'}`} className="h-full min-h-0">
    <Panel id="releases" label="Releases" surface="page" fill contentWidth="wide" minWidth={320}>
    <ListPanel title="Releases" key={`${session.user.id}:${props.orgId}:${project?.id ?? 'none'}`} views={{
      ariaLabel: "Release views", value: location.view, onChange: view => navigateReleases(project?.id ?? null, { view, change: null, file: null, imported: false, build: null, repository: null }),
      items: [{ value: 'changes', label: 'Changes' }, ...(allowed ? [{ value: 'builds' as const, label: 'Builds' }] : []), ...(session.canManageInstance ? [{ value: 'tracks' as const, label: 'Tracks' }] : [])],
      panels: {
        changes: project && (allowed || project.canReadGit)
          ? <ProjectChanges key={`${props.orgId}:${project.id}`} orgId={props.orgId} projectId={project.id} selected={location.change} file={location.file} imported={location.imported} canManageReleases={!!allowed} active={active && location.view === 'changes'} reviewHost={reviewHost} />
          : <EmptyList message={project ? 'You don’t have access to this project’s releases.' : 'Select a project to view changes.'} />,
        builds: project && allowed ? <ReleaseBuilds key={`${props.orgId}:${project.id}`} orgId={props.orgId} projectId={project.id} selected={location.build} repository={location.repository} active={active && location.view === 'builds'} /> : <EmptyList message="Select a project to view builds." />,
        tracks: session.canManageInstance ? <SystemReleaseTracks selected={location.track} active={active && location.view === 'tracks'} onSelect={track => navigateReleases(project?.id ?? null, { track })} /> : null,
      },
    }} />
    </Panel>
    <Panel id="change" label="Change review" hidden={stacked || !reviewing} minWidth={480}>
      {!stacked && <div ref={setReviewHost} className="flex h-full min-h-0 flex-1 flex-col" />}
    </Panel>
  </ReorderablePanels>
  {stacked && <WorkDrawer open={reviewing} title="Change review" onOpenChange={open => { if (!open) close(); }}
    finalFocus={() => active && returnChange.current ? document.querySelector<HTMLButtonElement>(`button[data-change-id="${CSS.escape(returnChange.current)}"]`) : false}>
    <div ref={setReviewHost} className="flex h-full min-h-0 flex-1 flex-col" />
  </WorkDrawer>}
  </>;
}

function ProjectChanges({ orgId, projectId, selected, file, imported, canManageReleases, active, reviewHost }: { orgId: string; projectId: string; selected: string | null; file: string | null; imported: boolean; canManageReleases: boolean; active: boolean; reviewHost: HTMLElement | null }) {
  const { session } = useAuth();
  const userId = session.user.id;
  const queryClient = useQueryClient();
  const changesKey = useMemo(() => releasesChangesKey(orgId, projectId, userId), [orgId, projectId, userId]);
  const sourceKey = useMemo(() => releasesSourceProviderKey(orgId, projectId, userId), [orgId, projectId, userId]);
  const detailKey = useMemo(() => releasesChangeDetailKey(orgId, projectId, userId, selected), [orgId, projectId, userId, selected]);

  const [detail, setDetail] = useState<ReleaseChange | null>(() => selected ? (queryClient.getQueryData<ReleaseChange>(detailKey) ?? null) : null);
  const [loadError, setLoadError] = useState('');
  const [detailError, setDetailError] = useState('');
  // The change is not in this project, nor in another the member may read: trying again cannot help.
  const [detailMissing, setDetailMissing] = useState(false);
  const [uncertain, setUncertain] = useState('');
  const [busy, setBusy] = useState(false);
  const [rejecting, setRejecting] = useState(false);
  const [section, setSection] = useState<'overview' | 'evidence' | 'diff'>('overview');
  useEffect(() => { setSection(file ? 'diff' : 'overview'); }, [selected, file]);
  const [detailCycle, setDetailCycle] = useState(0);
  const frozen = useRef<ReleaseChange | null>(detail);
  const loadedReview = useRef("");
  const alive = useRef(true);
  const currentReview = useRef({ active, selected });
  currentReview.current = { active, selected };
  const failedReview = useRef('');
  const startedRead = useRef<boolean | ChangeAction>(false);
  const requestedRecorded = useRef(false);

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  const sourceQuery = useQuery({
    queryKey: sourceKey,
    enabled: active,
    staleTime: 5 * 60_000,
    retry: false,
    queryFn: ({ signal }) => request<{ provider?: string | null }>(`/api/v1/admin/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(projectId)}/source`, { signal })
      .then(value => value?.provider ?? null),
  });
  const sourceProvider = sourceQuery.data ?? null;

  const changesQuery = useQuery<{ changes: ReleaseChange[]; errors?: string[] } | null>({
    queryKey: changesKey,
    enabled: active,
    staleTime: 5_000,
    retry: false,
    refetchInterval: active ? () => (typeof document !== 'undefined' && document.hidden ? false : 5000) : false,
    queryFn: async ({ signal }) => {
      if (!queryClient.getQueryData(changesKey) && !requestedRecorded.current) {
        requestedRecorded.current = true;
        if (queryClient.getQueryData(sourceKey) !== 'github') {
          void loadRecordedChanges(orgId, projectId, signal).then(value => {
            if (signal.aborted || !alive.current || !value.changes.length) return;
            queryClient.setQueryData<{ changes: ReleaseChange[]; errors?: string[] } | null>(changesKey, prev => prev ?? value);
          }).catch(() => { /* The full list reports its own failure. */ });
        }
      }
      const started = startedRead.current;
      startedRead.current = false;
      try {
        const value = await loadChanges(orgId, projectId, signal);
        if (!alive.current || signal.aborted) return value;
        setLoadError('');
        setUncertain('');
        // Keep an open review pinned to its exact revision even when the queue changes.
        const saved = frozen.current;
        if (saved && !['pending', 'available', 'draft'].includes(saved.state)) {
          const updated = value.changes.find(item => item.id === saved.id);
          if (updated?.headSha === saved.headSha) {
            frozen.current = { ...saved, ...updated };
            setDetail(frozen.current);
          }
        }
        return value;
      } catch (failure) {
        if (!signal.aborted && alive.current) {
          const shown = queryClient.getQueryData(changesKey) != null;
          const outcome = failedReadOutcome(failure, { shown, started: !!started });
          if (outcome === 'refused') {
            queryClient.setQueryData(changesKey, null);
            frozen.current = null;
            loadedReview.current = "";
            setDetail(null);
            setLoadError(userMessage(failure));
          } else if (outcome === 'in-place') {
            setLoadError(userMessage(failure));
          } else if (outcome === 'toast') {
            if (typeof started === 'string') toast.warning(reloadAfter[started], { id: 'releases:changes', description: userMessage(failure) });
          }
        }
        throw failure;
      }
    },
  });

  const changes = changesQuery.data?.changes ?? [];
  const warnings = changesQuery.data?.errors ?? [];
  const loading = changesQuery.data == null && !loadError;
  const reviewLoading = Boolean(selected && !detail && !detailMissing && !detailError && !loadError);

  const refresh = useCallback(async (started: boolean | ChangeAction) => {
    startedRead.current = started;
    await changesQuery.refetch();
  }, [changesQuery]);

  const prefetchChange = useCallback((change: ReleaseChange) => {
    void queryClient.prefetchQuery({
      queryKey: releasesChangeDetailKey(orgId, projectId, userId, change.id),
      queryFn: ({ signal }) => loadChange(orgId, projectId, change.id, signal),
      staleTime: 30_000,
    });
  }, [queryClient, orgId, projectId, userId]);

  useEffect(() => {
    if (!active) return;
    const reviewKey = `${selected}:${detailCycle}`;
    if (frozen.current?.id === selected && loadedReview.current === reviewKey) return;
    const controller = new AbortController();
    const cached = selected ? queryClient.getQueryData<ReleaseChange>(detailKey) ?? null : null;
    if (frozen.current?.id !== selected) {
      frozen.current = cached;
      setDetail(cached);
    }
    setDetailError('');
    setDetailMissing(false);
    const missing = () => { frozen.current = null; loadedReview.current = ""; setDetail(null); setDetailMissing(true); };
    if (selected) {
      const fetchDetail = detailCycle === 0 && cached
        ? queryClient.ensureQueryData({
            queryKey: detailKey,
            queryFn: ({ signal }) => loadChange(orgId, projectId, selected, signal),
            revalidateIfStale: true,
          })
        : queryClient.fetchQuery({
            queryKey: detailKey,
            queryFn: ({ signal }) => loadChange(orgId, projectId, selected, signal),
            staleTime: 0,
          });
      void fetchDetail.then(value => {
        if (!controller.signal.aborted && alive.current) {
          loadedReview.current = reviewKey;
          frozen.current = value;
          setDetail(value);
        }
      }).catch(failure => {
        if (controller.signal.aborted || !alive.current) return;
        // A link can name the wrong project: open the change in its own project when the member may read it there.
        if (failure instanceof ApiError && failure.status === 404) {
          void changeProject(orgId, selected, controller.signal).then(owner => {
            if (controller.signal.aborted) return;
            if (owner && owner !== projectId) navigateReleases(owner, { change: selected }, true);
            else missing();
          }).catch(() => { if (!controller.signal.aborted) missing(); });
          return;
        }
        // A repeat of a key that already failed is a tab return, not the person asking again.
        const started = failedReview.current !== reviewKey;
        failedReview.current = reviewKey;
        const outcome = failedReadOutcome(failure, { shown: !!frozen.current, started });
        if (outcome === 'refused') {
          queryClient.removeQueries({ queryKey: detailKey, exact: true });
          frozen.current = null; loadedReview.current = ""; setDetail(null); setDetailError(userMessage(failure));
        } else if (outcome === 'in-place') setDetailError(userMessage(failure));
        else if (outcome === 'toast') toast.error(userMessage(failure), { id: 'releases:detail' });
      });
    }
    return () => controller.abort();
  }, [orgId, projectId, selected, detailCycle, active, detailKey, queryClient]);

  async function act(action: ChangeAction) {
    if (!detail || busy) return;
    setBusy(true); setUncertain('');
    const previousDetail = detail;
    const previousChanges = queryClient.getQueryData<{ changes: ReleaseChange[]; errors?: string[] }>(changesKey);
    const optimistic = applyOptimisticChangeAction(detail, action);
    frozen.current = optimistic;
    setDetail(optimistic);
    queryClient.setQueryData(detailKey, optimistic);
    if (previousChanges) {
      queryClient.setQueryData(changesKey, {
        ...previousChanges,
        changes: previousChanges.changes.map(item => (item.id === detail.id ? { ...item, ...optimistic } : item)),
      });
    }
    try {
      let value!: ReleaseChange;
      const outcome = await runAction(async () => { value = await changeAction(orgId, projectId, previousDetail, action); },
        { toastId: 'releases:review', onUncertain: setUncertain, describe: failure => alive.current ? userMessage(failure) : null });
      if (outcome !== 'ok') {
        if (alive.current) {
          frozen.current = previousDetail;
          setDetail(previousDetail);
          queryClient.setQueryData(detailKey, previousDetail);
          if (previousChanges) queryClient.setQueryData(changesKey, previousChanges);
          // A change raised from a member's branch follows it: an approval of a head it moved past is refused, and
          // the review reloads at the new head so one more click approves that.
          if (action === 'approve') setDetailCycle(cycle => cycle + 1);
        }
        return;
      }
      if (!alive.current) return;
      queryClient.setQueryData(releasesChangeDetailKey(orgId, projectId, userId, value.id), value);
      if (currentReview.current.active && currentReview.current.selected === previousDetail.id && releasesRoute(effectiveHash())) {
        frozen.current = value; setDetail(value);
        if (value.id !== selected) navigateReleases(projectId, { change: value.id, file: null });
        await refresh(action);
      } else {
        void queryClient.invalidateQueries({ queryKey: changesKey });
      }
    } finally { if (alive.current) { setBusy(false); setRejecting(false); } }
  }
  const close = () => { setRejecting(false); navigateReleases(projectId, { change: null, file: null, imported: false }); };
  const updated = detail && changes.find(item => item.id === detail.id);
  const newerRevision = updated && (updated.headSha !== detail?.headSha || updated.baseSha !== detail?.baseSha);
  // A held change moves on without its reader (Studio merges the base, or its thread resolves a conflict), so the
  // review follows it instead of waiting for a click.
  const moved = detail?.state === 'held' && !!updated && (updated.state !== detail.state || updated.headSha !== detail.headSha);
  useEffect(() => { if (moved && !busy) setDetailCycle(value => value + 1); }, [moved, busy]);
  // A thread's change its base branch moved past is accepted too: Studio then brings the thread up to date.
  const acceptable = !!detail && detail.provider === 'our_git' && detail.id.startsWith('thread:') && (detail.state === 'available' || detail.state === 'held') && detail.canReview;
  return <div className="flex min-h-0 min-w-0 flex-1 flex-col gap-4 [&>*]:min-w-0">
    {loadError && <ReleaseNotice action={<Button variant="outline" size="sm" onClick={() => void refresh(true)}>Try again</Button>}>{loadError}</ReleaseNotice>}
    {warnings.map((warning, i) => <ReleaseNotice key={i} role="status" tone="warning">{warning}</ReleaseNotice>)}
    {reviewHost && createPortal(imported ? <ImportedSourceReview org={orgId} project={projectId} onClose={close} />
      : selected ? detail ? <section aria-label="Change review" className="flex h-full min-h-0 flex-1 flex-col" aria-busy={busy}>
        <DocumentPaneToolbar title={<PageTabs ariaLabel="Change review views" value={section} onChange={setSection}
          items={[{ value: 'overview', label: 'Overview' }, { value: 'evidence', label: 'Evidence' }, { value: 'diff', label: 'Diff' }]} />}
          actions={<Button variant="ghost" size="icon-sm" aria-label="Close review" disabled={busy} onClick={close}><X size={16} /></Button>} />
        <div className="grid min-h-0 flex-1 auto-rows-max grid-cols-1 content-start gap-4 overflow-y-auto overscroll-contain [&>*]:min-w-0">
        <ChangeReviewHeader change={detail} summary={section === 'overview'} />
        {uncertain && <ReleaseNotice>{uncertain}</ReleaseNotice>}
        {(newerRevision || detail.latestChangeId) && <ReleaseNotice role="status" action={<Button variant="outline" size="sm" disabled={busy} onClick={() => {
          if (detail.latestChangeId && !newerRevision) navigateReleases(projectId, { change: detail.latestChangeId, file: null });
          else setDetailCycle(value => value + 1);
        }}>Review latest revision</Button>}>A newer revision is available.</ReleaseNotice>}
        {rejecting && detail.canReject && <ConfirmInline label={`Reject ${detail.title}`}
          message={`Reject ${detail.title}? ${PRODUCT_NAME} closes this change without merging.`}
          confirmLabel={busy ? 'Rejecting…' : 'Reject change'} busy={busy} onCancel={() => setRejecting(false)} onConfirm={() => void act('reject')} />}
        {acceptable && <p className="text-sm text-muted-foreground">{detail.state === 'held'
          ? `Accept this change and ${PRODUCT_NAME} brings its thread up to date with ${detail.baseBranch}, then returns it for approval. Someone with Merge Git approves and merges it.`
          : 'Accept submits this exact revision for approval. Someone with Merge Git approves and merges it.'}</p>}
        {detail.blockers.map((blocker, i) => <ReleaseNotice key={i} role="status" tone="destructive">{blocker}</ReleaseNotice>)}
        {(() => { const note = mergeNote(detail); return note && !(note.conflict && detail.blockers.length) ? <p role="status" className={note.conflict ? 'text-sm text-destructive' : 'text-sm text-muted-foreground'}>{note.text}</p> : null; })()}
        {detail.state === 'rejected' && <p role="status" className="text-sm text-muted-foreground">Rejected.</p>}
        <div className="grid gap-4 [&[hidden]]:hidden" hidden={section !== 'overview'}>
        <EvidenceCheckNotice check={detail.evidenceCheck} onOpen={() => setSection('evidence')} />
        {(detail.checks.length > 0 || detail.url || detail.mergeSha) && <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-3">
          {detail.checks.length > 0 && <section aria-label="Checks" className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-xs">{detail.checks.map((check, i) => <span key={`${check.name}:${i}`} className="inline-flex items-center gap-1.5">
            {check.state === 'passed' ? <Check size={14} className="text-success" aria-hidden="true" /> : check.state === 'failed' ? <X size={14} className="text-destructive" aria-hidden="true" /> : <Circle size={14} className="text-muted-foreground" aria-hidden="true" />}
            <span>{check.name}: {check.reportOnly ? (check.state === 'passed' ? 'Passed' : check.state === 'failed' ? 'Failed' : check.missingToolchain ? 'oss-verdict is not installed' : check.verdictStatus === 'insufficient_evidence' || check.evidence?.some(item => item.observation.reason_code === 'evidence_unavailable') ? 'Insufficient evidence' : check.verdictStatus === 'error' ? 'Verdict error' : check.unavailable || check.verdictStatus === 'unavailable' ? 'Verdict unavailable' : 'No verdict evidence yet') : (check.state === 'passed' ? 'Passed' : check.state === 'failed' ? 'Failed' : 'Pending')}{check.reportOnly && ' (report only)'}</span></span>)}</section>}
          <div className={`flex flex-wrap items-center gap-2 ${detail.checks.length ? 'sm:ml-auto' : ''}`}>
            {detail.url && <Button variant="outline" size="sm" render={<a href={detail.url} target="_blank" rel="noreferrer" />} nativeButton={false}>Open pull request</Button>}
            {detail.mergeSha && canManageReleases && <Button variant="outline" size="sm" onClick={() => navigateReleases(projectId, { view: 'builds', build: null, repository: detail.repositoryId })}>View builds</Button>}
          </div>
        </div>}
        {detail.checks.filter(check => check.reportOnly).map((check, i) => <div key={i} className="grid gap-2 text-sm">
          {check.output && !check.evidence?.length && <pre className="overflow-auto whitespace-pre-wrap rounded-md bg-muted p-3">{check.output}</pre>}
          {check.explanation && <p><strong>{check.name}:</strong> {check.explanation}{check.state === 'failed' && check.falsifier && <> · Falsifier: {check.falsifier}</>}</p>}
          {check.contractHash && <p className="break-all text-xs text-muted-foreground">Contract: {check.contractHash}</p>}
          {check.evidence?.map((item) => <div key={item.id} id={`verdict-evidence-${check.verdictId}-${item.id}`} className="grid gap-2">
            <p className="text-muted-foreground"><a href={`#verdict-evidence-${check.verdictId}-${item.id}`} onClick={event => { event.preventDefault(); document.getElementById(`verdict-evidence-${check.verdictId}-${item.id}`)?.scrollIntoView(); }}>Evidence #{item.id}</a>{item.procedure_id && ` · ${item.procedure_id}`}{item.observation.result && ` · ${item.observation.result}`}{item.observation.exit_code != null && ` · exit ${item.observation.exit_code}`}{item.collection_status && ` · ${item.collection_status}`}</p>
            {item.observation.result === 'skip' && item.observation.note && <p>{item.observation.note}</p>}
            {item.observation.measurement && <p>Latency: {item.observation.measurement.baseline_ms} ms baseline → {item.observation.measurement.candidate_ms} ms candidate · {Math.abs(Math.round((1 - item.observation.measurement.candidate_ms / item.observation.measurement.baseline_ms) * 1000) / 10)}% {item.observation.measurement.candidate_ms <= item.observation.measurement.baseline_ms ? 'lower' : 'higher'} · threshold ≤ {item.observation.measurement.threshold_ratio} · {item.observation.measurement.samples} samples · {item.observation.measurement.provenance}</p>}
            {item.observation.output_tail && <pre className="overflow-auto whitespace-pre-wrap rounded-md bg-muted p-3">{item.observation.output_tail}</pre>}
            {item.limitations?.map((limitation, index) => <p key={index} className="text-muted-foreground">{limitation}</p>)}
          </div>)}
          {check.explanation && !check.evidence?.length && <p className="text-muted-foreground">No evidence was weighed for this obligation.</p>}
        </div>)}
        {detail.checks.some(check => check.reportOnly && check.explanation) && <p className="text-xs text-muted-foreground">oss-verdict evidence records are observations cited by a verdict. Studio evaluation evidence displays verification records; these verdict observations retain their own identifiers and facts.</p>}
        </div>
        <div hidden={section !== 'evidence'} className="grid gap-4 [&[hidden]]:hidden">
        <EvidenceCheckNotice check={detail.evidenceCheck} />
        {changeTarget(detail.id) && <EvidenceSection key={detail.id} orgId={orgId} projectId={projectId} target={changeTarget(detail.id)!} headSha={detail.headSha} onAdded={() => setDetailCycle(value => value + 1)} />}
        </div>
        <div hidden={section !== 'diff'} className="grid gap-4 [&[hidden]]:hidden">
        <ChangeReviewFacts change={detail} />
        {detail.state !== 'rejected' && <ReleaseDiff change={detail} file={file} onFile={path => navigateReleases(projectId, { file: path })} />}
        </div>
        </div>
        <ChangeReviewActions change={detail} busy={busy} acceptable={acceptable} onApprove={() => void act('approve')} onAccept={() => void act('review')}
          onReject={rejecting ? undefined : () => setRejecting(true)} />
      </section> : <><div className="flex items-center justify-between"><StatusRegion className="text-sm text-muted-foreground">{detailMissing ? 'Change not found.' : (detailError || loadError) && 'Review unavailable.'}</StatusRegion><Button variant="ghost" size="icon-sm" aria-label="Close review" disabled={busy} onClick={close}><X size={16} /></Button></div>
        {detailMissing ? <ReleaseNotice role="status">This change wasn’t found in this project. Check the link, or open a change from the list.</ReleaseNotice>
          : detailError || loadError ? <ReleaseNotice action={<Button variant="outline" size="sm" onClick={() => { if (loadError) void refresh(true); setDetailCycle(value => value + 1); }}>Try again</Button>}>{detailError || loadError}</ReleaseNotice> : <LoadingPulse label="Loading review…" />}</>
      : null, reviewHost)}
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <ChangeCollection changes={changes} loading={loading} hideLoadingIndicator={reviewLoading} error={!!loadError} projectId={projectId} orgId={orgId} selectedId={selected} onPrefetch={prefetchChange}
        actions={sourceProvider === 'our_git' ? <Button variant="outline" size="sm" onClick={() => navigateReleases(projectId, { imported: true, change: null, file: null })}>Review imported source</Button> : undefined} />
    </div>
  </div>;
}
