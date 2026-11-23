import { repositoryLabel } from './repository-label.mjs';
import { useEffect, useRef, useState } from 'react';
import { Ban, Check, Circle, GitMerge, X } from 'lucide-react';
import { request } from './api';
import { useAuth } from './auth/AuthBoundary';
import type { ProjectSettingsProps } from './components/ProjectSettings';
import { Button } from './components/ui/button';
import { Badge } from './components/ui/badge';
import { PageHeader } from './components/PageHeader';
import { PageTabs } from './components/PageTabs';
import { ChangeCollection } from './ChangeCollection';
import { EmptyList } from './components/EmptyList';
import { ConfirmInline } from './components/ConfirmInline';
import { ImportedSourceReview } from './ImportedSourceReview';
import { LoadingPulse } from './components/LoadingPulse';
import { StatusRegion } from './components/StatusRegion';
import { ReleaseBuilds } from './ReleaseBuilds';
import { ReleaseDiff } from './ReleaseDiff';
import { EvidenceSection } from './EvidenceSection';
import { changeTarget } from './evidence.mjs';
import { SystemReleaseTracks } from './SystemReleaseTracks';
import { changeLabels } from './change-labels.mjs';
import { changeAction, loadChange, loadChanges, loadRecordedChanges, navigateReleases, releaseLocation, type ReleaseChange } from './release-changes';
import { releasesRoute } from './managed-releases';
import './releases.css';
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
  useEffect(() => {
    if (!active) return;
    const update = () => { if (releasesRoute(window.location.hash)) setLocation(releaseLocation()); };
    update();
    window.addEventListener('hashchange', update);
    return () => window.removeEventListener('hashchange', update);
  }, [active]);
  const project = session.projects.find(value => value.id === props.projectId && value.orgId === props.orgId);
  const allowed = session.organizations.find(value => value.id === props.orgId)?.canManageOrganization;
  return <section aria-label="Releases" className="release-workspace">
    <PageHeader title="Releases" />
    <PageTabs key={`${session.user.id}:${props.orgId}:${project?.id ?? 'none'}`} variant="tabs" ariaLabel="Release views" value={location.view} onChange={view => navigateReleases(project?.id ?? null, { view, change: null, file: null, imported: false, build: null, repository: null })}
      items={[{ value: 'changes', label: 'Changes' }, ...(allowed ? [{ value: 'builds' as const, label: 'Builds' }] : []), ...(session.canManageInstance ? [{ value: 'tracks' as const, label: 'Tracks' }] : [])]}
      panels={{
        changes: project && (allowed || project.canReadGit)
          ? <ProjectChanges key={`${props.orgId}:${project.id}`} orgId={props.orgId} projectId={project.id} selected={location.change} file={location.file} imported={location.imported} canManageReleases={!!allowed} active={active && location.view === 'changes'} />
          : <EmptyList message={project ? 'You don’t have access to this project’s releases.' : 'Select a project to view changes.'} />,
        builds: project && allowed ? <ReleaseBuilds key={`${props.orgId}:${project.id}`} orgId={props.orgId} projectId={project.id} selected={location.build} repository={location.repository} active={active && location.view === 'builds'} /> : <EmptyList message="Select a project to view builds." />,
        tracks: session.canManageInstance ? <SystemReleaseTracks selected={location.track} active={active && location.view === 'tracks'} onSelect={track => navigateReleases(project?.id ?? null, { track })} /> : null,
      }} />
  </section>;
}

function ProjectChanges({ orgId, projectId, selected, file, imported, canManageReleases, active }: { orgId: string; projectId: string; selected: string | null; file: string | null; imported: boolean; canManageReleases: boolean; active: boolean }) {
  const [changes, setChanges] = useState<ReleaseChange[]>([]);
  const [detail, setDetail] = useState<ReleaseChange | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [detailError, setDetailError] = useState('');
  const [uncertain, setUncertain] = useState('');
  const [warnings, setWarnings] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [rejecting, setRejecting] = useState(false);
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
    if (selected) void loadChange(orgId, projectId, selected, controller.signal).then(value => {
      if (!controller.signal.aborted) { loadedReview.current = reviewKey; frozen.current = value; setDetail(value); }
    }).catch(failure => {
      if (controller.signal.aborted) return;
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
      if (await runAction(async () => { value = await changeAction(orgId, projectId, detail, action); },
        { toastId: 'releases:review', onUncertain: setUncertain, describe: failure => alive.current ? userMessage(failure) : null }) !== 'ok' || !alive.current) return;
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
  return <div className="release-workspace" aria-busy={busy}>
    {loadError && <div role="alert" className="release-notice"><span>{loadError}</span>{!selected && <Button variant="outline" size="sm" onClick={() => void refresh(true)}>Try again</Button>}</div>}
    {uncertain && <div role="alert" className="release-notice"><span>{uncertain}</span></div>}
    {warnings.map((warning, i) => <p role="status" key={i} className="text-sm text-muted-foreground">{warning}</p>)}
    {imported ? <ImportedSourceReview org={orgId} project={projectId} onClose={close} />
      : selected ? detail ? <section className="release-detail" aria-label="Change review">
        <header className="release-detail-header">
          <div className="min-w-0"><h2>{detail.title}</h2><div className="release-metadata"><span title={detail.repository}>{repositoryLabel(detail.repository)}</span><span>{detail.branch} → {detail.baseBranch}</span>{detail.author && <span>{detail.author}</span>}<code title={detail.headSha}>{detail.headSha.slice(0, 12)}</code></div></div>
          <div className="release-detail-actions">
            <Badge variant={detail.state === 'held' ? 'destructive' : 'secondary'}>{changeLabels[detail.state]}</Badge>
            {detail.canApprove ? <Button disabled={busy} onClick={() => void act('approve')}><GitMerge />{busy ? 'Approving…' : 'Approve and merge'}</Button>
              : acceptable && <Button disabled={busy} onClick={() => void act('review')}><Check />{busy ? 'Accepting…' : 'Accept'}</Button>}
            {detail.canReject && !rejecting && <Button variant="outline" disabled={busy} onClick={() => setRejecting(true)}><Ban />Reject</Button>}
            <Button variant="ghost" size="icon-sm" aria-label="Close review" disabled={busy} onClick={close}><X size={16} /></Button>
          </div>
        </header>
        {(newerRevision || detail.latestChangeId) && <div className="release-notice" role="status"><span>A newer revision is available.</span><Button variant="outline" size="sm" disabled={busy} onClick={() => {
          if (detail.latestChangeId && !newerRevision) navigateReleases(projectId, { change: detail.latestChangeId, file: null });
          else setDetailCycle(value => value + 1);
        }}>Review latest revision</Button></div>}
        {rejecting && detail.canReject && <ConfirmInline label={`Reject ${detail.title}`}
          message={`Reject ${detail.title}? Studio records the rejection and deletes ${detail.branch}. Its unmerged commits are discarded.`}
          confirmLabel={busy ? 'Rejecting…' : 'Reject change'} busy={busy} onCancel={() => setRejecting(false)} onConfirm={() => void act('reject')} />}
        {acceptable && <p className="text-sm text-muted-foreground">{detail.state === 'held'
          ? `Accept this change and Studio brings its thread up to date with ${detail.baseBranch}, then returns it for approval. Someone with Merge Git approves and merges it.`
          : 'Accept submits this exact revision for approval. Someone with Merge Git approves and merges it.'}</p>}
        {detail.blockers.map((blocker, i) => <p key={i} role="status" className="text-sm text-destructive">{blocker}</p>)}
        {(detail.checks.length > 0 || detail.url || detail.threadId || detail.mergeSha) && <div className="release-review-context">
          <section aria-label="Checks" className="flex flex-wrap gap-x-5 gap-y-2">{detail.checks.map((check, i) => <span key={`${check.name}:${i}`} className="release-stage">{check.state === 'passed' ? <Check size={14} /> : <Circle size={14} />}<span>{check.name}: {check.state === 'passed' ? 'Passed' : check.state === 'failed' ? 'Failed' : 'Pending'}</span></span>)}</section>
          <div className="flex flex-wrap items-center gap-3">
            {detail.threadId && <Button variant="outline" size="sm" render={<a href={`#thread=${encodeURIComponent(detail.threadId)}`} />} nativeButton={false}>Open thread</Button>}
            {detail.url && <Button variant="outline" size="sm" render={<a href={detail.url} target="_blank" rel="noreferrer" />} nativeButton={false}>Open pull request</Button>}
            {detail.mergeSha && canManageReleases && <Button variant="outline" size="sm" onClick={() => navigateReleases(projectId, { view: 'builds', build: null, repository: detail.repositoryId })}>View builds</Button>}
          </div>
        </div>}
        {changeTarget(detail.id) && <EvidenceSection key={detail.id} orgId={orgId} projectId={projectId} target={changeTarget(detail.id)!} headSha={detail.headSha} />}
        {detail.state === 'rejected' ? <p role="status" className="text-sm text-muted-foreground">Rejected. Studio retired {detail.branch}.</p>
          : <ReleaseDiff change={detail} file={file} onFile={path => navigateReleases(projectId, { file: path })} />}
      </section> : <><div className="flex items-center justify-between"><StatusRegion className="text-sm text-muted-foreground">{detailError && 'Review unavailable.'}</StatusRegion><Button variant="ghost" size="icon-sm" aria-label="Close review" disabled={busy} onClick={close}><X size={16} /></Button></div>
        {detailError ? <div role="alert" className="release-notice"><span>{detailError}</span></div> : !loadError && <LoadingPulse label="Loading review…" />}</>
      : null}
    <div hidden={!!selected || imported}>
      <ChangeCollection changes={changes} loading={loading} error={!!loadError} projectId={projectId} orgId={orgId}
        actions={sourceProvider === 'our_git' ? <Button variant="outline" size="sm" onClick={() => navigateReleases(projectId, { imported: true, change: null, file: null })}>Review imported source</Button> : undefined} />
    </div>
  </div>;
}
