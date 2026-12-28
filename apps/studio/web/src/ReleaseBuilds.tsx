import { SettingsActions } from './components/SettingsSection';
import { BuildConnection } from "./Infrastructure";
import { EvidenceSection } from './EvidenceSection';
import { buildTarget } from './evidence.mjs';
import { navigateReleases } from './release-changes';
import { Field, formClass } from './admin/AdminControls';
import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Check, X } from 'lucide-react';
import { useAuth } from './auth/AuthBoundary';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { EmptyList } from './components/EmptyList';
import { Shimmer } from './components/Shimmer';
import { PillPicker } from './components/PillPicker';
import { StatusPill, type StatusTone } from './components/StatusPill';
import { CommitId, DetailHeader, DetailTitle, MetaLine, ReleaseNotice, SectionTitle } from './release-parts';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';
import { ListToolbar } from './components/ListToolbar';
import { SearchInput } from './components/SearchInput';
import { LoadingPulse } from './components/LoadingPulse';
import { loadReleases, saveReleaseSettings, loadBuildDetails, artifactDownload, type ReleaseOverview, type ReleaseConfiguration, type ReleaseBuild, type BuildSettings, type BuildDetails } from './managed-releases';
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';
import { releasesBuildDetailKey, releasesBuildsKey } from './workspace-query-keys.mjs';

const stateLabel = { queued: 'Queued', running: 'Building', succeeded: 'Build passed', failed: 'Build failed', superseded: 'Superseded' };
const stateTone: Record<ReleaseBuild['state'], StatusTone> = { queued: 'waiting', running: 'waiting', succeeded: 'done', failed: 'attention', superseded: 'ended' };
/** `fresh`: the last re-read answered, so a running build's status moves. */
function BuildStatus({ state, fresh }: { state: ReleaseBuild['state']; fresh: boolean }) { return <StatusPill tone={stateTone[state]} working={fresh && state === 'running'}>{stateLabel[state]}</StatusPill>; }
function buildTitle(build: ReleaseBuild) {
  return build.change?.title?.trim() || `Build ${build.id.slice(0, 12)}`;
}
function buildFacts(build: ReleaseBuild) {
  const config = build.configuration;
  return [config?.recipe, config?.platform, config?.environment].filter(Boolean).join(' · ');
}
function unix(value?: number | null) { return typeof value === 'number' && Number.isFinite(value) ? value : null; }
function formatDuration(seconds: number) {
  const total = Math.max(0, Math.floor(seconds));
  if (total < 60) return `${total}s`;
  const minutes = Math.floor(total / 60);
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  const rem = minutes % 60;
  if (hours < 48) return rem ? `${hours}h ${rem}m` : `${hours}h`;
  const days = Math.floor(hours / 24);
  const hr = hours % 24;
  return hr ? `${days}d ${hr}h` : `${days}d`;
}
function statusMoment(build: ReleaseBuild, finishedAt?: number | null) {
  const now = Math.floor(Date.now() / 1000);
  const started = unix(build.started_at);
  const finished = unix(build.finished_at) ?? unix(finishedAt);
  if (finished != null && build.state !== 'running' && build.state !== 'queued') return { at: finished, duration: started == null ? null : finished - started };
  if (build.state === 'running' && started != null) return { at: started, duration: now - started };
  return null;
}
function BuildTimes({ build, finishedAt }: { build: ReleaseBuild; finishedAt?: number | null }) {
  const moment = statusMoment(build, finishedAt);
  if (!moment) return null;
  const shown = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
  const text = `${shown.format(moment.at * 1000)}${moment.duration != null ? ` · ${formatDuration(moment.duration)}` : ''}`;
  return <time className="release-when truncate" dateTime={new Date(moment.at * 1000).toISOString()} title={text}>{text}</time>;
}
// ponytail: per-browser convenience only; storage may be blocked, so every access is guarded.
function remembered(projectId: string) {
  try { return JSON.parse(localStorage.getItem(`studio:releases:${projectId}:builds`) ?? '{}') as { repository?: string; statuses?: string[] }; } catch { return {}; }
}
function remember(projectId: string, patch: { repository?: string | null; statuses?: string[] }) {
  try { localStorage.setItem(`studio:releases:${projectId}:builds`, JSON.stringify({ ...remembered(projectId), ...patch })); } catch { /* storage unavailable */ }
}
function editable(config: ReleaseConfiguration | null, canCreate = false): BuildSettings | null {
  if (!config && canCreate) return { mode: 'disabled', recipe: 'release.json', platform: 'linux/amd64', requiredChecks: ['test'], expectedRevision: 0, environment: '' };
  return config ? {
    mode: config.mode, publicationMethod: config.publicationMethod ?? 'destination', recipe: config.recipe, platform: config.platform, requiredChecks: config.requiredChecks, expectedRevision: config.revision, environment: config.environment ?? '',
  } : null;
}

function hasActiveBuilds(overview: ReleaseOverview | undefined): boolean {
  return !!overview?.builds?.some(build => build.state === 'queued' || build.state === 'running');
}

function hasActiveBuildDetail(detail: BuildDetails | undefined): boolean {
  if (!detail) return false;
  if (detail.build.state === 'queued' || detail.build.state === 'running') return true;
  if (detail.actions?.some(action => action.state === 'queued' || action.state === 'running')) return true;
  if (detail.publications?.some(pub => pub.state === 'queued' || pub.state === 'running')) return true;
  return false;
}

export function ReleaseBuilds({ orgId, projectId, selected = null, repository = null, active = true }: { orgId: string; projectId: string; selected?: string | null; repository?: string | null; active?: boolean }) {
  const { session } = useAuth();
  const userId = session.user.id;
  const queryClient = useQueryClient();
  const storedRepository = !repository && !selected ? (remembered(projectId).repository ?? null) : null;
  const cachedStoredOverview = storedRepository
    ? queryClient.getQueryData<ReleaseOverview>(releasesBuildsKey(orgId, projectId, userId, storedRepository))
    : undefined;
  const effectiveRepository = repository ?? (cachedStoredOverview?.repositories?.some(item => item.repositoryId === storedRepository) ? storedRepository : null);

  const buildsKey = useMemo(() => releasesBuildsKey(orgId, projectId, userId, effectiveRepository), [orgId, projectId, userId, effectiveRepository]);
  const detailKey = useMemo(() => releasesBuildDetailKey(orgId, projectId, userId, effectiveRepository, selected), [orgId, projectId, userId, effectiveRepository, selected]);

  const [form, setForm] = useState<BuildSettings | null>(null);
  const [checks, setChecks] = useState('');
  const [loadError, setLoadError] = useState('');
  const [saveError, setSaveError] = useState('');
  const saveErrorId = useId();
  const [busy, setBusy] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [statuses, setStatuses] = useState<string[]>(() => remembered(projectId).statuses ?? []);
  const alive = useRef(true);
  const dirtyState = useRef(false);
  const saving = useRef(false);
  const startedRead = useRef(false);
  const formRepo = useRef<string | null>(null);

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  const buildsQuery = useQuery<ReleaseOverview | null>({
    queryKey: buildsKey,
    enabled: active && !selected,
    staleTime: 60_000,
    retry: false,
    refetchOnWindowFocus: 'always',
    refetchInterval: active && !selected ? query => (typeof document !== 'undefined' && document.hidden ? false : hasActiveBuilds(query.state.data ?? undefined) ? 5000 : false) : false,
    placeholderData: (previousData, previousQuery) => {
      const prevKey = previousQuery?.queryKey;
      if (
        Array.isArray(prevKey) &&
        prevKey[0] === 'releases' &&
        prevKey[1] === 'builds' &&
        prevKey[2] === (orgId || '') &&
        prevKey[3] === (projectId || '') &&
        prevKey[4] === (userId || '')
      ) {
        return previousData;
      }
      return undefined;
    },
    queryFn: async ({ signal }) => {
      const started = startedRead.current;
      startedRead.current = false;
      try {
        const value = await loadReleases(orgId, projectId, signal, effectiveRepository);
        if (!alive.current || signal.aborted) return value;
        setLoadError('');
        return value;
      } catch (failure) {
        if (!signal.aborted && alive.current) {
          const shown = queryClient.getQueryData(buildsKey) != null;
          const outcome = failedReadOutcome(failure, { shown, started });
          if (outcome === 'refused') {
            queryClient.setQueryData(buildsKey, null);
            setForm(null);
            setChecks('');
            setLoadError(userMessage(failure));
          } else if (outcome === 'in-place') {
            setLoadError(userMessage(failure));
          } else if (outcome === 'toast') {
            toast.error(userMessage(failure), { id: 'builds:load' });
          }
        }
        throw failure;
      }
    },
  });

  const detailQuery = useQuery<BuildDetails | null>({
    queryKey: detailKey,
    enabled: active && !!selected,
    staleTime: 60_000,
    retry: false,
    refetchOnWindowFocus: 'always',
    refetchInterval: active && !!selected ? query => (typeof document !== 'undefined' && document.hidden ? false : hasActiveBuildDetail(query.state.data ?? undefined) ? 5000 : false) : false,
    queryFn: async ({ signal }) => {
      const started = startedRead.current;
      startedRead.current = false;
      try {
        const value = await loadBuildDetails(orgId, projectId, selected!, signal, effectiveRepository);
        if (!alive.current || signal.aborted) return value;
        setLoadError('');
        return value;
      } catch (failure) {
        if (!signal.aborted && alive.current) {
          const shown = queryClient.getQueryData(detailKey) != null;
          const outcome = failedReadOutcome(failure, { shown, started });
          if (outcome === 'refused') {
            queryClient.setQueryData(detailKey, null);
            setLoadError(userMessage(failure));
          } else if (outcome === 'in-place') {
            setLoadError(userMessage(failure));
          } else if (outcome === 'toast') {
            toast.error(userMessage(failure), { id: 'builds:load' });
          }
        }
        throw failure;
      }
    },
  });

  const data = buildsQuery.data ?? null;
  const configuration = data?.configuration;
  const dirty = !!(form && (!configuration ? form.mode !== 'disabled' : (form.mode !== configuration.mode || form.recipe !== configuration.recipe || (form.publicationMethod ?? 'destination') !== (configuration.publicationMethod ?? 'destination') || form.platform !== configuration.platform || (form.environment ?? '') !== (configuration.environment ?? '') || (form.mode !== 'disabled' && data?.variablesChanged) || JSON.stringify(checks.split(',').map(value => value.trim()).filter(Boolean)) !== JSON.stringify(configuration.requiredChecks))));
  dirtyState.current = dirty;

  useEffect(() => {
    if (!data || buildsQuery.isPlaceholderData || saving.current) return;
    const repoKey = effectiveRepository ?? '';
    const repoChanged = formRepo.current !== repoKey;
    const next = data.configurationEditable === false ? null : editable(data.available ? data.configuration : null, data.available && !!data.source);
    if (repoChanged || !dirtyState.current || data.configurationEditable === false) {
      formRepo.current = repoKey;
      setForm(next);
      setChecks(next?.requiredChecks.join(', ') ?? '');
    }
  }, [data, buildsQuery.isPlaceholderData, effectiveRepository]);

  function retryLoad() {
    startedRead.current = true;
    if (selected) void detailQuery.refetch();
    else void buildsQuery.refetch();
  }

  useEffect(() => {
    if (!active) return;
    const onVisibility = () => {
      if (document.hidden || saving.current) return;
      if (selected) void detailQuery.refetch();
      else void buildsQuery.refetch();
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  }, [active, selected, buildsQuery.refetch, detailQuery.refetch]);

  async function save() {
    if (!form || busy || !dirty) return;
    saving.current = true;
    setBusy(true); setSaveError('');
    await queryClient.cancelQueries({ queryKey: buildsKey });
    try {
      const configuration = await saveReleaseSettings(orgId, projectId, { ...form, requiredChecks: checks.split(',').map(value => value.trim()).filter(Boolean) }, effectiveRepository);
      if (alive.current) {
        queryClient.setQueryData<ReleaseOverview | null>(buildsKey, current => current ? { ...current, configuration, variablesChanged: false } : current);
        void queryClient.invalidateQueries({ queryKey: buildsKey, refetchType: 'none' });
        setForm(editable(configuration));
        setChecks(configuration.requiredChecks.join(', '));
        toast.success('Release settings saved.', { id: 'builds:settings' });
      }
    } catch (failure) { if (alive.current) setSaveError(userMessage(failure)); }
    finally { saving.current = false; if (alive.current) setBusy(false); }
  }
  useEffect(() => { remember(projectId, { statuses }); }, [projectId, statuses]);
  useEffect(() => {
    if (repository) { remember(projectId, { repository }); return; }
    const stored = remembered(projectId).repository;
    if (active && !selected && stored && data?.repositories?.some(item => item.repositoryId === stored)) navigateReleases(projectId, { view: 'builds', build: null, repository: stored }, true);
  }, [projectId, repository, selected, data, active]);
  const builds = (data?.builds ?? []).filter(build => (!statuses.length || statuses.includes(build.state))
    && [build.id, build.source.commit_sha, build.source.branch_ref, stateLabel[build.state], build.change?.title ?? '', build.change?.author ?? '', ...(build.change?.files ?? []), build.configuration?.recipe ?? ''].some(value => value.toLowerCase().includes(query.trim().toLowerCase())));
  // The remembered repository is opened by the effect above, so the page doesn't ask for one meanwhile.
  const restoring = !!data?.repositories?.some(item => item.repositoryId === storedRepository);
  const close = () => { setSaveError(''); setSettingsOpen(false); navigateReleases(projectId, { build: null }); };
  const detail = selected ? (detailQuery.data ?? null) : null;
  return <section className="grid min-w-0 gap-4 [&>*]:min-w-0" aria-label="Builds" aria-busy={busy}>
    {loadError && <ReleaseNotice action={<Button variant="outline" size="sm" disabled={busy} onClick={retryLoad}>Try again</Button>}>{loadError}</ReleaseNotice>}
    {settingsOpen ? <>
      <DetailHeader actions={<Button variant="ghost" size="icon-sm" aria-label="Close build settings" onClick={close}><X /></Button>}><DetailTitle>Build settings</DetailTitle></DetailHeader>
    <BuildConnection org={orgId} project={projectId} />
    {form && <form aria-label="Build settings" aria-describedby={saveError ? saveErrorId : undefined} className={formClass} onSubmit={event => { event.preventDefault(); void save(); }}>
      <Field label="Release mode"><PillPicker ariaLabel="Release mode" variant="field" disabled={busy} value={form.mode} onChange={mode => setForm({ ...form, mode: mode as BuildSettings['mode'], publicationMethod: data?.publicationAvailable ? (form.publicationMethod ?? 'destination') : 'recipe' })} options={[{ value: 'disabled', label: 'Off' }, { value: 'build_only', label: 'Build only' }, ...((data?.publicationAvailable || data?.postBuildAvailable) ? [{ value: 'publish', label: 'Build and publish' }] : []), ...(data?.postBuildAvailable ? [{ value: 'deploy', label: 'Build, publish and deploy' }] : [])]} /></Field>
      {data?.postBuildAvailable && (form.mode === 'publish' || form.mode === 'deploy') && <Field label="Publication"><PillPicker ariaLabel="Publication" variant="field" disabled={busy} value={form.publicationMethod ?? 'destination'} onChange={value => setForm({...form,publicationMethod:value as 'destination'|'recipe'})} options={[...(data.publicationAvailable ? [{value:'destination',label:'Configured destination'}] : []),{value:'recipe',label:'Recipe function'}]} /></Field>}
      <Field label="Build environment"><Input value={form.environment ?? ''} placeholder="Project default" maxLength={128} pattern="[a-zA-Z0-9_.-]*" disabled={busy} onChange={event => setForm({ ...form, environment: event.target.value })} /></Field>
      <p className="text-sm text-muted-foreground">Release variables and secret versions are captured when these settings are saved. Environment values override project defaults by name.</p>
      {data?.variablesChanged && form.mode !== 'disabled' && <p role="status" className="text-sm">Release variables or secret versions have changed. Save settings to apply them.</p>}
      {!!configuration?.publicationSecretNames?.length && <p className="text-sm text-muted-foreground">Publication secrets: {configuration.publicationSecretNames.join(', ')}</p>}
      {!!configuration?.deploymentSecretNames?.length && <p className="text-sm text-muted-foreground">Deployment secrets: {configuration.deploymentSecretNames.join(', ')}</p>}
      {!!configuration?.secretNames?.length && <p className="text-sm text-muted-foreground">Build secrets: {configuration.secretNames.join(', ')}</p>}
      {!!configuration?.variableNames?.length && <p className="text-sm text-muted-foreground">Build variables: {configuration.variableNames.join(', ')}</p>}
      <Field label="Recipe"><Input value={form.recipe} required maxLength={1024} disabled={busy} onChange={event => setForm({ ...form, recipe: event.target.value })} /></Field>
      <Field label="Platform"><Input value={form.platform} required maxLength={128} disabled={busy} onChange={event => setForm({ ...form, platform: event.target.value })} /></Field>
      <Field label="Required checks"><Input value={checks} placeholder="test, lint" disabled={busy} onChange={event => setChecks(event.target.value)} /></Field>
      {saveError && <p id={saveErrorId} role="alert" className="text-sm text-destructive">{saveError}</p>}
      <SettingsActions><Button type="submit" size="sm" disabled={busy || !dirty}>Save settings</Button>{dirty && <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={() => { setForm(editable(data?.configuration ?? null, !!data?.source)); setChecks(data?.configuration?.requiredChecks.join(', ') ?? 'test'); }}>Discard changes</Button>}</SettingsActions>
    </form>}
    </> : selected ? <>
      <DetailHeader actions={<>{detail && <BuildStatus state={detail.build.state} fresh={!detailQuery.isError} />}<Button variant="ghost" size="icon-sm" aria-label="Close build details" onClick={close}><X /></Button></>}>
        <DetailTitle>{detail ? buildTitle(detail.build) : 'Build details'}</DetailTitle>
        <MetaLine><CommitId sha={selected} length={12} />{detail && <span>{detail.build.source.branch_ref.replace('refs/heads/', '')}</span>}{detail && buildFacts(detail.build) && <span>{buildFacts(detail.build)}</span>}{detail?.build.change?.author && <span>{detail.build.change.author}</span>}{detail && <BuildTimes build={detail.build} finishedAt={detail.result?.completed_at} />}</MetaLine>
      </DetailHeader>
      {detail ? <BuildResult detail={detail} orgId={orgId} projectId={projectId} repository={repository} fresh={!detailQuery.isError} /> : !loadError && <LoadingPulse label="Loading build…" />}
    </> : <>
      <ListToolbar search={<SearchInput label="Search builds" value={query} onChange={setQuery} />} filters={[
        { ariaLabel: 'Filter build status', singularLabel: 'Status', pluralLabel: 'Statuses', values: statuses, onChange: setStatuses, options: Object.entries(stateLabel).map(([value, label]) => ({ value, label })) },
      ]} pickers={(data?.repositories?.length ?? 0) > 1 ? [{
        ariaLabel: 'Repository', value: repository ?? '',
        onChange: id => {
          setSettingsOpen(false);
          remember(projectId, { repository: id || null });
          navigateReleases(projectId, { view: 'builds', build: null, repository: id || null });
        },
        options: [{ value: '', label: 'Select repository' }, ...data!.repositories!.map(item => ({ value: item.repositoryId, label: item.name }))],
      }] : undefined} actions={data?.available && <Button variant="outline" size="sm" onClick={() => setSettingsOpen(true)}>Build settings</Button>} />
      {!data && !loadError && <LoadingPulse label="Loading builds…" />}
      {data && !data.available && (repository || (data.repositories?.length ?? 0) <= 1) && <EmptyList message="Releases aren’t configured for this project." />}
      {data && !data.available && !repository && !restoring && (data.repositories?.length ?? 0) > 1 && <EmptyList message="Select a repository to see its builds." />}
      {data?.available && !data.configuration && !data.source && <EmptyList message="Select a source repository to set up releases." action={{ label: 'Open Source', onClick: () => { window.location.hash = `settings/projects/${encodeURIComponent(projectId)}/source`; } }} />}
      {data?.available && data.source && <p className="text-sm text-muted-foreground wrap-anywhere">{data.source.name} · {data.source.branch}</p>}
      {data?.configurationEditable !== false && data?.variablesChanged && <p role="status" className="text-sm">Build settings have changed. Open Build settings to apply them.</p>}
      {data?.available && data.configuration && !form && <p className="text-sm text-muted-foreground">Build settings are managed by this installation.</p>}
      {!!builds.length && <BuildTable builds={builds} fresh={!buildsQuery.isError} onOpen={build => navigateReleases(projectId, { build })} />}
      {data?.available && (data.configuration || data.source) && builds.length === 0 && <EmptyList message={(data.builds?.length ?? 0) > 0 ? 'No matching builds.' : configuration?.mode === 'disabled' ? 'Builds are off.' : 'No builds yet.'} />}
    </>}
  </section>;
}

/** A section of a build's page: a small heading over its lines. */
function BuildSection({ label, title, children }: { label: string; title: string; children: ReactNode }) {
  return <section aria-label={label} className="grid min-w-0 gap-2 [&>*]:min-w-0"><SectionTitle>{title}</SectionTitle><div className="grid min-w-0 gap-1 text-sm [&>*]:min-w-0 [&_p]:m-0">{children}</div></section>;
}
const fileLink = 'underline decoration-border underline-offset-4 hover:decoration-current';

function BuildResult({ detail, orgId, projectId, repository, fresh }: { detail: BuildDetails; orgId: string; projectId: string; repository: string | null; fresh: boolean }) {
  const result = detail.result?.outcome;
  const inputs = [
    ...Object.entries(detail.build.configuration?.source_inputs ?? {}).map(([name, revision]) => `${name}${revision.commit_sha ? ` ${revision.commit_sha.slice(0, 7)}` : ''}`),
    ...Object.values(detail.build.configuration?.artifact_inputs ?? {}).flatMap(input => (input.artifacts ?? []).map(artifact => artifact.name)),
  ];
  const download = (file: { sha384: string } | { sha256: string }) =>
    artifactDownload(orgId, projectId, detail.build.id, 'sha384' in file ? file.sha384 : file.sha256, repository);
  return <div className="grid min-w-0 gap-6 [&>*]:min-w-0">
    {buildTarget(detail.build.id) && <EvidenceSection key={detail.build.id} orgId={orgId} projectId={projectId} target={buildTarget(detail.build.id)!} of="build" />}
    {result?.code && <p role="status" className="m-0 text-sm text-destructive">Failure: {result.code}</p>}
    {!!result?.checks?.length && <BuildSection label="Build checks" title="Checks">{result.checks.map(check => <p key={check.name} className="flex min-w-0 items-start gap-1.5">
      {check.passed ? <Check size={14} className="mt-0.5 shrink-0 text-success" aria-hidden="true" /> : <X size={14} className="mt-0.5 shrink-0 text-destructive" aria-hidden="true" />}<span className="min-w-0 wrap-anywhere">{check.name}: {check.passed ? 'Passed' : 'Failed'}</span></p>)}</BuildSection>}
    {!!detail.build.change?.files?.length && <BuildSection label="Changed files" title="Changed files">{detail.build.change.files.map(file => <p className="font-mono text-xs wrap-anywhere" key={file}>{file}</p>)}</BuildSection>}
    {!!inputs.length && <BuildSection label="Build inputs" title="Inputs">{inputs.map(input => <p className="wrap-anywhere" key={input}>{input}</p>)}</BuildSection>}
    <BuildSection label="Build source" title="Source"><code className="font-mono text-xs wrap-anywhere">{detail.build.source.commit_sha}</code></BuildSection>
    {!!result?.artifacts?.length && <BuildSection label="Build artifacts" title="Artifacts">{result.artifacts.map(artifact => <p className="wrap-anywhere" key={artifact.name}>
      <a className={fileLink} href={download(artifact)} download={artifact.name.split('/').pop()}>{artifact.name}</a><span className="text-muted-foreground"> · {artifact.size.toLocaleString()} {artifact.size === 1 ? 'byte' : 'bytes'}</span></p>)}</BuildSection>}
    {!!detail.result?.logs?.length && <BuildSection label="Build logs" title="Logs">{detail.result.logs.map(log => <p className="wrap-anywhere" key={download(log)}>
      <a className={fileLink} href={download(log)} download={log.name.split('/').pop()}>{log.name}</a></p>)}</BuildSection>}
    {!!(detail.actions?.length || detail.publications.length) && <BuildSection label="Publication and deployment" title="Publication and deployment">
      {detail.actions?.map(action => <p key={action.id}><Shimmer active={fresh && action.state === 'running'}>{action.phase === 'publication' ? 'Publication' : 'Deployment'} {action.state}</Shimmer> · attempt {action.attempt}{action.failure_code ? ` · ${action.failure_code.replaceAll('_', ' ')}` : ''}{action.logs?.map(log => <span key={download(log)}> · <a className={fileLink} href={download(log)} download={log.name.split('/').pop()}>{log.name}</a></span>)}</p>)}
      {detail.publications.map(publication => <p key={publication.id}><Shimmer active={fresh && publication.state === 'running'}>Publication {publication.state}</Shimmer>{publication.failure_code ? ` · ${publication.failure_code.replaceAll('_', ' ')}` : ''}</p>)}
    </BuildSection>}
  </div>;
}

/** The build history as a table: Build, Status, Time, Branch, Commit and User. Below the md width each row stacks,
 * the build's title and files first, then its state, time and branch, so the page never scrolls sideways. The
 * `release-table` and `release-when` classes are test hooks. */
function BuildTable({ builds, onOpen, fresh }: { builds: ReleaseBuild[]; onOpen: (id: string) => void; fresh: boolean }) {
  return <div className="-mx-2"><Table aria-label="Build history" surface="plain" className="release-table table-fixed @max-4xl/table:block">
    <TableHeader className="@max-4xl/table:hidden"><TableRow>
      <TableHead>Build</TableHead><TableHead className="w-32">Status</TableHead><TableHead className="w-36">Time</TableHead><TableHead className="w-40">Branch</TableHead><TableHead className="w-28">Commit</TableHead><TableHead className="w-32">User</TableHead>
    </TableRow></TableHeader>
    <TableBody className="@max-4xl/table:block">{builds.map(build => {
      const files = build.change?.files ?? [];
      return <TableRow key={build.id} className="list-row cursor-pointer @max-4xl/table:flex @max-4xl/table:flex-wrap @max-4xl/table:items-center @max-4xl/table:gap-x-3 @max-4xl/table:gap-y-1.5 @max-4xl/table:border-b @max-4xl/table:px-2 @max-4xl/table:py-2.5 @max-4xl/table:[&>td]:border-b-0" onClick={() => onOpen(build.id)}>
        <TableCell className="min-w-0 py-2.5 align-top @max-4xl/table:w-full @max-4xl/table:p-0">
          <button type="button" className="list-row-title flex w-full min-w-0 items-center gap-2 rounded-md text-left font-medium focus-visible:outline-2" title={buildTitle(build)} dir="auto"
            onClick={event => { event.stopPropagation(); onOpen(build.id); }}>
            <span className="min-w-0 truncate">{buildTitle(build)}</span>
          </button>
          {!!files.length && <div className="list-row-subtitle mt-0.5 truncate text-xs text-muted-foreground" title={files.join(', ')}>{files.slice(0, 2).join(', ')}{files.length > 2 ? ` · ${files.length - 2} more` : ''}</div>}
        </TableCell>
        <TableCell className="py-2.5 align-top @max-4xl/table:p-0"><BuildStatus state={build.state} fresh={fresh} /></TableCell>
        <TableCell className="py-2.5 align-top text-xs text-muted-foreground @max-4xl/table:p-0"><BuildTimes build={build} /></TableCell>
        <TableCell className="truncate py-2.5 align-top text-xs @max-4xl/table:min-w-0 @max-4xl/table:p-0 @max-4xl/table:text-muted-foreground" title={build.source.branch_ref}>{build.source.branch_ref.replace('refs/heads/', '')}</TableCell>
        <TableCell className="py-2.5 align-top @max-4xl/table:hidden"><CommitId sha={build.source.commit_sha} length={12} /></TableCell>
        <TableCell className="truncate py-2.5 align-top text-sm @max-4xl/table:min-w-0 @max-4xl/table:p-0 @max-4xl/table:text-xs @max-4xl/table:text-muted-foreground" title={build.change?.author}>{build.change?.author}</TableCell>
      </TableRow>;
    })}</TableBody>
  </Table></div>;
}
