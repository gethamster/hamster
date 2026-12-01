import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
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
import { ReleaseNotice } from './release-parts';
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';
import { runAction } from './run-action';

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
    const update = () => { if (releasesRoute(window.location.hash)) setLocation(releaseLocation()); };
    update();
    window.addEventListener('hashchange', update);
    return () => window.removeEventListener('hashchange', update);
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
  const [changes, setChanges] = useState<ReleaseChange[]>([]);
  const [detail, setDetail] = useState<ReleaseChange | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [detailError, setDetailError] = useState('');
  // The change is not in this project, nor in another the member may read: trying again cannot help.
  const [detailMissing, setDetailMissing] = useState(false);
  const [uncertain, setUncertain] = useState('');
  const [warnings, setWarnings] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [rejecting, setRejecting] = useState(false);
  const [section, setSection] = useState<'overview' | 'evidence' | 'diff'>('overview');
  useEffect(() => { setSection(file ? 'diff' : 'overview'); }, [selected, file]);
  const [detailCycle, setDetailCycle] = useState(0);
  const [sourceProvider, setSourceProvider] = useState<string | null>(null);
  const pending = useRef(false);
  const generation = useRef(0);
  const frozen = useRef<ReleaseChange | null>(null);
  const loadedReview = useRef("");
  const alive = useRef(true);
  const receivedChanges = useRef(false);
  const refreshedAt = useRef(0);
  const currentReview = useRef({ active, selected });
  currentReview.current = { active, selected };
  // A ref, because the poll closure outlives this render.
  const shown = useRef({ changes: false, detail });
  shown.current = { changes: !loading && !loadError, detail };
  const failedReview = useRef('');
  // A person's reload that finds a poll in flight hands its report to that poll.
  const startedRead = useRef<boolean | ChangeAction>(false);
  async function refresh(started: boolean | ChangeAction, signal?: AbortSignal) {
    if (pending.current) { if (started) startedRead.current = started; return; }
    pending.current = true;
    startedRead.current = started;
    const current = generation.current;
    try {
      const value = await loadChanges(orgId, projectId, signal);
      if (!alive.current || signal?.aborted || current !== generation.current) return;
      receivedChanges.current = true;
      refreshedAt.current = Date.now();
      setChanges(value.changes); setWarnings(value.errors ?? []); setLoadError(''); setUncertain('');
      // Keep an open review pinned to its exact revision even when the queue changes.
      const saved = frozen.current;
      if (saved && !['pending', 'available', 'draft'].includes(saved.state)) {
        const updated = value.changes.find(item => item.id === saved.id);
        if (updated?.headSha === saved.headSha) { frozen.current = { ...saved, ...updated }; setDetail(frozen.current); }
      }
    } catch (failure) {
      if (!signal?.aborted && alive.current && current === generation.current) {
        const outcome = failedReadOutcome(failure, { shown: shown.current.changes, started: !!startedRead.current });
        if (outcome === 'refused') {
          receivedChanges.current = true;
          setChanges([]);
          setWarnings([]);
          frozen.current = null;
          loadedReview.current = "";
          setDetail(null);
          setLoadError(userMessage(failure));
        } else if (outcome === 'in-place') setLoadError(userMessage(failure));
        else if (outcome === 'toast') {
          const after = startedRead.current;
          if (typeof after === 'string') toast.warning(reloadAfter[after], { id: 'releases:changes', description: userMessage(failure) });
        }
      }
    }
    finally { if (alive.current && current === generation.current) setLoading(false); if (current === generation.current) pending.current = false; }
  }
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  useEffect(() => {
    if (!active || sourceProvider !== null) return;
    const controller = new AbortController();
    // Source connection only controls the optional imported-history workflow.
    request<{ provider: string }>(`/api/v1/admin/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(projectId)}/source`, { signal: controller.signal })
      .then(value => { if (!controller.signal.aborted) setSourceProvider(value.provider); }).catch(() => {});
    return () => controller.abort();
  }, [orgId, projectId, active]);
  useEffect(() => {
    if (!active) return;
    const controller = new AbortController();
    let requestedRecorded = false;
    const load = () => {
      if (document.hidden) return;
      if (!receivedChanges.current && !requestedRecorded) {
        requestedRecorded = true;
        void loadRecordedChanges(orgId, projectId, controller.signal).then(value => {
          if (controller.signal.aborted || receivedChanges.current || !value.changes.length) return;
          receivedChanges.current = true;
          setChanges(value.changes);
          setLoading(false);
        }).catch(() => { /* The full list reports its own failure. */ });
      }
      void refresh(false, controller.signal);
    };
    if (Date.now() - refreshedAt.current >= 5000) load();
    const timer = window.setInterval(load, 5000);
    document.addEventListener('visibilitychange', load);
    return () => { generation.current++; pending.current = false; controller.abort(); clearInterval(timer); document.removeEventListener('visibilitychange', load); };
  }, [orgId, projectId, active]);
  useEffect(() => {
    if (!active) return;
    const reviewKey = `${selected}:${detailCycle}`;
    if (frozen.current?.id === selected && loadedReview.current === reviewKey) return;
    const controller = new AbortController();
    if (frozen.current?.id !== selected) { frozen.current = null; setDetail(null); }
    setDetailError('');
    setDetailMissing(false);
    const missing = () => { frozen.current = null; loadedReview.current = ""; setDetail(null); setDetailMissing(true); };
    if (selected) void loadChange(orgId, projectId, selected, controller.signal).then(value => {
      if (!controller.signal.aborted) { loadedReview.current = reviewKey; frozen.current = value; setDetail(value); }
    }).catch(failure => {
      if (controller.signal.aborted) return;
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
      const outcome = failedReadOutcome(failure, { shown: shown.current.detail, started });
      if (outcome === 'refused') { frozen.current = null; loadedReview.current = ""; setDetail(null); setDetailError(userMessage(failure)); }
      else if (outcome === 'in-place') setDetailError(userMessage(failure));
      else if (outcome === 'toast') toast.error(userMessage(failure), { id: 'releases:detail' });
    });
    return () => controller.abort();
  }, [orgId, projectId, selected, detailCycle, active]);
  async function act(action: ChangeAction) {
    if (!detail || busy) return;
    setBusy(true); setUncertain('');
    try {
      let value!: ReleaseChange;
      const outcome = await runAction(async () => { value = await changeAction(orgId, projectId, detail, action); },
        { toastId: 'releases:review', onUncertain: setUncertain, describe: failure => alive.current ? userMessage(failure) : null });
      // A change raised from a member's branch follows it: an approval of a head it moved past is refused, and
      // the review reloads at the new head so one more click approves that.
      if (outcome !== 'ok' && action === 'approve' && alive.current) setDetailCycle(cycle => cycle + 1);
      if (outcome !== 'ok' || !alive.current) return;
      // A queue read still in flight started before the action landed, so it carries the change as it was (an
      // approved change back at Awaiting approval, with Approve and merge). Discard it and read the queue again.
      generation.current++; pending.current = false;
      if (currentReview.current.active && currentReview.current.selected === detail.id && releasesRoute(window.location.hash)) {
        frozen.current = value; setDetail(value);
        if (value.id !== selected) navigateReleases(projectId, { change: value.id, file: null });
        await refresh(action);
      } else {
        refreshedAt.current = 0;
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
    {warnings.map((warning, i) => <p role="status" key={i} className="text-sm text-muted-foreground">{warning}</p>)}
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
          message={`Reject ${detail.title}? ${PRODUCT_NAME} records the rejection and deletes ${detail.branch}. Its unmerged commits are discarded.`}
          confirmLabel={busy ? 'Rejecting…' : 'Reject change'} busy={busy} onCancel={() => setRejecting(false)} onConfirm={() => void act('reject')} />}
        {acceptable && <p className="text-sm text-muted-foreground">{detail.state === 'held'
          ? `Accept this change and ${PRODUCT_NAME} brings its thread up to date with ${detail.baseBranch}, then returns it for approval. Someone with Merge Git approves and merges it.`
          : 'Accept submits this exact revision for approval. Someone with Merge Git approves and merges it.'}</p>}
        {detail.blockers.map((blocker, i) => <ReleaseNotice key={i} role="status" tone="destructive">{blocker}</ReleaseNotice>)}
        {(() => { const note = mergeNote(detail); return note && !(note.conflict && detail.blockers.length) ? <p role="status" className={note.conflict ? 'text-sm text-destructive' : 'text-sm text-muted-foreground'}>{note.text}</p> : null; })()}
        {detail.state === 'rejected' && <p role="status" className="text-sm text-muted-foreground">Rejected. {PRODUCT_NAME} retired {detail.branch}.</p>}
        <div className="grid gap-4 [&[hidden]]:hidden" hidden={section !== 'overview'}>
        <EvidenceCheckNotice check={detail.evidenceCheck} onOpen={() => setSection('evidence')} />
        {(detail.checks.length > 0 || detail.url || detail.mergeSha) && <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-3">
          {detail.checks.length > 0 && <section aria-label="Checks" className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-xs">{detail.checks.map((check, i) => <span key={`${check.name}:${i}`} className="inline-flex items-center gap-1.5">
            {check.state === 'passed' ? <Check size={14} className="text-success" aria-hidden="true" /> : check.state === 'failed' ? <X size={14} className="text-destructive" aria-hidden="true" /> : <Circle size={14} className="text-muted-foreground" aria-hidden="true" />}
            <span>{check.name}: {check.reportOnly ? (check.state === 'passed' ? 'Accept' : check.state === 'failed' ? 'Reject' : 'No verdict recorded') : (check.state === 'passed' ? 'Passed' : check.state === 'failed' ? 'Failed' : 'Pending')}{check.reportOnly && ' (report only)'}</span></span>)}</section>}
          <div className={`flex flex-wrap items-center gap-2 ${detail.checks.length ? 'sm:ml-auto' : ''}`}>
            {detail.url && <Button variant="outline" size="sm" render={<a href={detail.url} target="_blank" rel="noreferrer" />} nativeButton={false}>Open pull request</Button>}
            {detail.mergeSha && canManageReleases && <Button variant="outline" size="sm" onClick={() => navigateReleases(projectId, { view: 'builds', build: null, repository: detail.repositoryId })}>View builds</Button>}
          </div>
        </div>}
        {detail.checks.filter(check => check.reportOnly).map((check, i) => <div key={i} className="grid gap-2 text-sm">
          <p className="text-muted-foreground">{check.output ? 'Only the recorded output tail is shown; earlier output may be missing.' : 'No verdict output was recorded.'}</p>
          {check.output && <pre className="overflow-auto whitespace-pre-wrap rounded-md bg-muted p-3">{check.output}</pre>}
        </div>)}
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
      <ChangeCollection changes={changes} loading={loading} error={!!loadError} projectId={projectId} orgId={orgId} selectedId={selected}
        actions={sourceProvider === 'our_git' ? <Button variant="outline" size="sm" onClick={() => navigateReleases(projectId, { imported: true, change: null, file: null })}>Review imported source</Button> : undefined} />
    </div>
  </div>;
}
