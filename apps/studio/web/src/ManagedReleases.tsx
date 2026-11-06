import { useEffect, useRef, useState } from 'react';
import { ArrowLeft, ArrowRight, Check, Circle, GitBranch, GitMerge, GitPullRequest, RefreshCw } from 'lucide-react';
import { request } from './api';
import { useAuth } from './auth/AuthBoundary';
import type { ProjectSettingsProps } from './components/ProjectSettings';
import { Button } from './components/ui/button';
import { Badge } from './components/ui/badge';
import { PageHeader } from './components/PageHeader';
import { PageTabs } from './components/PageTabs';
import { ListRow } from './components/ListRow';
import { EmptyList } from './components/EmptyList';
import { ImportedSourceReview } from './ImportedSourceReview';
import { ReleaseBuilds } from './ReleaseBuilds';
import { ReleaseDiff } from './ReleaseDiff';
import { SystemReleaseTracks } from './SystemReleaseTracks';
import { changeAction, loadChange, loadChanges, navigateReleases, releaseLocation, type ReleaseChange } from './release-changes';
import './releases.css';

export const changeLabels: Record<ReleaseChange['state'], string> = {
  available: 'Changes available', pending: 'Awaiting approval', approved: 'Approved', merging: 'Merging',
  merged: 'Merged', held: 'Needs attention', closed: 'Closed', draft: 'Draft',
};
const groups = [
  { title: 'Needs attention', states: ['pending', 'held'] },
  { title: 'In progress', states: ['available', 'draft', 'approved', 'merging'] },
  { title: 'Completed', states: ['merged', 'closed'] },
];

export function ManagedReleases(props: ProjectSettingsProps) {
  const { session } = useAuth();
  const [location, setLocation] = useState(releaseLocation);
  useEffect(() => { const update = () => setLocation(releaseLocation()); window.addEventListener('hashchange', update); return () => window.removeEventListener('hashchange', update); }, []);
  const project = session.projects.find(value => value.id === props.projectId && value.orgId === props.orgId);
  const allowed = session.organizations.find(value => value.id === props.orgId)?.canManageOrganization;
  return <section aria-label="Releases" className="release-workspace">
    <PageHeader title="Releases" />
    <PageTabs variant="tabs" ariaLabel="Release views" value={location.view} onChange={view => navigateReleases(project?.id ?? null, { view })}
      items={[{ value: 'changes', label: 'Changes' }, { value: 'tracks', label: 'System tracks' }]}>
      {location.view === 'tracks' ? <SystemReleaseTracks selected={location.track} onSelect={track => navigateReleases(project?.id ?? null, { track })} />
        : project && allowed ? <ProjectChanges key={`${props.orgId}:${project.id}`} orgId={props.orgId} projectId={project.id} selected={location.change} file={location.file} />
        : <EmptyList message={project ? 'You don’t have access to this project’s releases.' : 'Select a project to view changes.'} />}
    </PageTabs>
  </section>;
}

function ProjectChanges({ orgId, projectId, selected, file }: { orgId: string; projectId: string; selected: string | null; file: string | null }) {
  const [changes, setChanges] = useState<ReleaseChange[]>([]);
  const [detail, setDetail] = useState<ReleaseChange | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [warnings, setWarnings] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  const [detailCycle, setDetailCycle] = useState(0);
  const [sourceProvider, setSourceProvider] = useState<string | null>(null);
  const pending = useRef(false);
  const generation = useRef(0);
  const selection = useRef(selected); selection.current = selected;
  const frozen = useRef<ReleaseChange | null>(null);
  const alive = useRef(true);
  async function refresh(signal?: AbortSignal) {
    if (pending.current) return;
    pending.current = true;
    const current = generation.current;
    try {
      const value = await loadChanges(orgId, projectId, signal);
      if (!alive.current || current !== generation.current) return;
      setChanges(value.changes); setWarnings(value.errors ?? []); setError('');
      // Keep an open review pinned to its exact revision even when the queue changes.
      const saved = frozen.current;
      if (saved && !['pending', 'available', 'draft'].includes(saved.state)) {
        const updated = value.changes.find(item => item.id === saved.id);
        if (updated?.headSha === saved.headSha) { frozen.current = { ...saved, ...updated }; setDetail(frozen.current); }
      }
    } catch (failure) { if (!signal?.aborted && alive.current && current === generation.current) setError((failure as Error).message); }
    finally { if (alive.current && current === generation.current) setLoading(false); if (current === generation.current) pending.current = false; }
  }
  useEffect(() => {
    alive.current = true;
    const controller = new AbortController();
    void refresh(controller.signal);
    // Source connection only controls the optional imported-history workflow.
    request<{ provider: string }>(`/api/v1/admin/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(projectId)}/source`, { signal: controller.signal })
      .then(value => { if (!controller.signal.aborted) setSourceProvider(value.provider); }).catch(() => {});
    const timer = window.setInterval(() => { if (!document.hidden) void refresh(controller.signal); }, 5000);
    const visible = () => { if (!document.hidden) void refresh(controller.signal); };
    document.addEventListener('visibilitychange', visible);
    return () => { alive.current = false; generation.current++; pending.current = false; controller.abort(); clearInterval(timer); document.removeEventListener('visibilitychange', visible); };
  }, [orgId, projectId]);
  useEffect(() => {
    const controller = new AbortController();
    frozen.current = null; setDetail(null);
    if (selected) void loadChange(orgId, projectId, selected, controller.signal).then(value => {
      if (!controller.signal.aborted) { frozen.current = value; setDetail(value); }
    }).catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => controller.abort();
  }, [orgId, projectId, selected, detailCycle]);
  async function act(action: 'review' | 'approve') {
    if (!detail || busy) return;
    setBusy(true); setError('');
    try {
      const value = await changeAction(orgId, projectId, detail, action);
      if (!alive.current) return;
      frozen.current = value; setDetail(value);
      if (value.id !== selected) navigateReleases(projectId, { change: value.id, file: null });
      await refresh();
    } catch (failure) { if (alive.current) setError((failure as Error).message); }
    finally { if (alive.current) setBusy(false); }
  }
  return <div className="release-workspace" aria-busy={busy}>
    <div className="flex flex-wrap items-center justify-between gap-2">
      {selected ? <Button variant="ghost" size="sm" onClick={() => navigateReleases(projectId, { change: null, file: null })}><ArrowLeft /> All changes</Button>
        : <div className="text-sm font-medium">Project changes</div>}
      <div className="flex gap-2">
        {sourceProvider === 'our_git' && !selected && <Button variant="ghost" size="sm" aria-expanded={importOpen} onClick={() => setImportOpen(value => !value)}>Review imported source</Button>}
        <Button variant="ghost" size="sm" disabled={busy || loading} onClick={() => { if (selected) setDetailCycle(value => value + 1); void refresh(); }}><RefreshCw /> Refresh</Button>
      </div>
    </div>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {warnings.map((warning, i) => <p role="status" key={i} className="text-sm text-muted-foreground">{warning}</p>)}
    {selected ? detail ? <div className="release-detail" aria-label="Change review">
      <div className="release-detail-header"><div><h2>{detail.title}</h2><div className="release-metadata"><span>{detail.repository}</span><span>{detail.branch} → {detail.baseBranch}</span>{detail.author && <span>{detail.author}</span>}{detail.threadId && <a className="underline underline-offset-4" href={`#thread=${encodeURIComponent(detail.threadId)}`}>Open thread</a>}<code title={detail.headSha}>{detail.headSha.slice(0, 12)}</code></div></div><Badge variant={detail.state === 'held' ? 'destructive' : 'secondary'}>{changeLabels[detail.state]}</Badge></div>
      <div className="release-stages" aria-label="Source progress">
        <span className="release-stage">{['approved', 'merging', 'merged'].includes(detail.state) ? <Check size={14} /> : <Circle size={14} />} Review</span><ArrowRight size={12} />
        <span className="release-stage">{detail.state === 'merged' ? <Check size={14} /> : <Circle size={14} />} Merge</span>
        {detail.url && <a href={detail.url} target="_blank" rel="noreferrer" className="underline underline-offset-4 ml-auto">Open pull request</a>}
      </div>
      {detail.blockers.map((blocker, i) => <p key={i} role="status" className="text-sm text-destructive">{blocker}</p>)}
      {detail.checks.length > 0 && <section aria-label="Checks" className="flex flex-wrap gap-x-5 gap-y-2">{detail.checks.map((check, i) => <span key={`${check.name}:${i}`} className="release-stage">{check.state === 'passed' ? <Check size={14} /> : <Circle size={14} />}<span>{check.name}: {check.state === 'passed' ? 'Passed' : check.state === 'failed' ? 'Failed' : 'Pending'}</span></span>)}</section>}
      <ReleaseDiff change={detail} file={file} onFile={path => navigateReleases(projectId, { file: path })} />
      {(detail.canApprove || (detail.provider === 'our_git' && detail.state === 'available' && detail.canReview)) && <div className="flex flex-wrap gap-2">
        {detail.canApprove ? <Button disabled={busy} onClick={() => void act('approve')}><GitMerge />{busy ? 'Merging…' : 'Approve and merge'}</Button>
          : detail.provider === 'our_git' && detail.state === 'available' && detail.canReview && <Button disabled={busy} onClick={() => void act('review')}>{busy ? 'Preparing review…' : 'Review this revision'}</Button>}
      </div>}
    </div> : !error && <p role="status" className="text-sm text-muted-foreground">Loading review…</p>
      : <>
        {importOpen && <ImportedSourceReview org={orgId} project={projectId} />}
        {loading ? <p role="status" className="text-sm text-muted-foreground">Loading changes…</p>
          : changes.length === 0 && !error ? <EmptyList message="No source changes to review." />
          : <div className="release-change-groups">{groups.map(group => {
            const rows = changes.filter(change => group.states.includes(change.state));
            return rows.length > 0 && <section className="release-change-group" key={group.title} aria-label={group.title}><h2>{group.title}</h2><div>{rows.map(change => <ListRow key={change.id} icon={change.provider === 'github' ? <GitPullRequest size={16} /> : <GitBranch size={16} />}
              title={change.title} subtitle={[change.repository, `${change.branch} → ${change.baseBranch}`, change.author].filter(Boolean).join(' · ')}
              trailing={<Badge variant={change.state === 'held' ? 'destructive' : 'secondary'}>{changeLabels[change.state]}</Badge>}
              onClick={() => navigateReleases(projectId, { change: change.id, file: null })} />)}</div></section>;
          })}</div>}
      </>}
    <ReleaseBuilds orgId={orgId} projectId={projectId} change={selected ? detail : null} />
  </div>;
}
