import { useEffect, useRef, useState } from 'react';
import { Package } from 'lucide-react';
import { useAuth } from './auth/AuthBoundary';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PillPicker } from './components/PillPicker';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { loadReleases, saveReleaseSettings, loadBuildDetails, artifactDownload, type ReleaseOverview, type ReleaseConfiguration, type BuildSettings, type BuildDetails } from './managed-releases';

const stateLabel = { queued: 'Queued', running: 'Building', succeeded: 'Build passed', failed: 'Build failed' };
function editable(config: ReleaseConfiguration | null, canCreate = false): BuildSettings | null {
  if (!config && canCreate) return { mode: 'disabled', recipe: 'release.json', platform: 'linux/amd64', requiredChecks: ['test'], expectedRevision: 0, environment: '' };
  return config ? {
    mode: config.mode, publicationMethod: config.publicationMethod ?? 'destination', recipe: config.recipe, platform: config.platform, requiredChecks: config.requiredChecks, expectedRevision: config.revision, environment: config.environment ?? '',
  } : null;
}

export function ManagedReleases({ orgId, projectId }: { orgId: string; projectId: string }) {
  const { session } = useAuth();
  const projects = session.projects.filter(project => project.orgId === orgId);
  const [selected, select] = useState(projectId);
  const current = projects.find(project => project.id === selected) ?? projects[0];
  return <section className="grid gap-5" aria-label="Releases">
    <PanelContentHeader title="Releases" />
    {current ? <>
      <PillPicker ariaLabel="Project" variant="field" value={current.id} onChange={select} options={projects.map(project => ({ value: project.id, label: project.name }))} />
      <ProjectReleases key={`${orgId}:${current.id}`} orgId={orgId} projectId={current.id} />
    </> : <p className="text-sm text-muted-foreground">Create a project to configure releases.</p>}
  </section>;
}

function ProjectReleases({ orgId, projectId }: { orgId: string; projectId: string }) {
  const [data, setData] = useState<ReleaseOverview | null>(null);
  const [form, setForm] = useState<BuildSettings | null>(null);
  const [checks, setChecks] = useState('');
  const [details, setDetails] = useState<Record<string, BuildDetails>>({});
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const alive = useRef(true);
  function accept(value: ReleaseOverview) {
    const next = editable(value.configuration, value.available && !!value.source);
    setData(value); setForm(next); setChecks(next?.requiredChecks.join(', ') ?? '');
  }
  useEffect(() => {
    alive.current = true;
    const controller = new AbortController();
    loadReleases(orgId, projectId, controller.signal).then(value => { if (alive.current) accept(value); })
      .catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => { alive.current = false; controller.abort(); };
  }, [orgId, projectId]);
  async function refresh() {
    if (busy) return;
    setBusy(true); setError(''); setNotice('');
    try {
      const [value, refreshed] = await Promise.all([loadReleases(orgId, projectId), Promise.all(Object.keys(details).map(async id => [id, await loadBuildDetails(orgId, projectId, id)] as const))]);
      if (alive.current) { accept(value); setDetails(Object.fromEntries(refreshed)); }
    }
    catch (failure) { if (alive.current) setError((failure as Error).message); }
    finally { if (alive.current) setBusy(false); }
  }
  const configuration = data?.configuration;
  const dirty = !!(form && (!configuration ? form.mode !== 'disabled' : (form.mode !== configuration.mode || form.recipe !== configuration.recipe || (form.publicationMethod ?? 'destination') !== (configuration.publicationMethod ?? 'destination') || form.platform !== configuration.platform || (form.environment ?? '') !== (configuration.environment ?? '') || (form.mode !== 'disabled' && data?.variablesChanged) || JSON.stringify(checks.split(',').map(value => value.trim()).filter(Boolean)) !== JSON.stringify(configuration.requiredChecks))));
  async function save() {
    if (!form || busy || !dirty) return;
    setBusy(true); setError(''); setNotice('');
    try {
      const configuration = await saveReleaseSettings(orgId, projectId, { ...form, requiredChecks: checks.split(',').map(value => value.trim()).filter(Boolean) });
      if (alive.current) { setData(current => current && { ...current, configuration, variablesChanged: false }); setForm(editable(configuration)); setChecks(configuration.requiredChecks.join(', ')); setNotice('Release settings saved.'); }
    } catch (failure) { if (alive.current) setError((failure as Error).message); }
    finally { if (alive.current) setBusy(false); }
  }
  async function show(build: string) {
    if (details[build]) return;
    try { const result = await loadBuildDetails(orgId, projectId, build); if (alive.current) setDetails(current => ({ ...current, [build]: result })); }
    catch (failure) { if (alive.current) setError((failure as Error).message); }
  }
  return <div className="grid gap-4" aria-busy={busy}>
    <div className="flex justify-end"><Button variant="ghost" size="sm" disabled={busy} onClick={() => void refresh()}>Refresh</Button></div>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {!data && !error && <p role="status" className="text-sm text-muted-foreground">Loading…</p>}
    {data && !data.available && <p className="text-sm text-muted-foreground">Managed Releases is not configured for this project.</p>}
    {data?.available && !data.configuration && !data.source && <p className="text-sm text-muted-foreground">Select one GitHub repository in Source before enabling managed Releases.</p>}
    {data?.source && !data.configuration && <p className="text-sm text-muted-foreground">{data.source.name} · {data.source.branch}</p>}
    {data?.configuration && <p className="text-sm text-muted-foreground">{data.configuration.source.repositoryId} · {data.configuration.source.branch}</p>}
    {form && <form className="grid gap-3" onSubmit={event => { event.preventDefault(); void save(); }}>
      <label className="grid gap-1 text-sm">Managed Releases<PillPicker ariaLabel="Managed Releases" variant="field" disabled={busy} value={form.mode} onChange={mode => setForm({ ...form, mode: mode as BuildSettings['mode'], publicationMethod: data?.publicationAvailable ? (form.publicationMethod ?? 'destination') : 'recipe' })} options={[{ value: 'disabled', label: 'Off' }, { value: 'build_only', label: 'Build only' }, ...((data?.publicationAvailable || data?.postBuildAvailable) ? [{ value: 'publish', label: 'Build and publish' }] : []), ...(data?.postBuildAvailable ? [{ value: 'deploy', label: 'Build, publish and deploy' }] : [])]} /></label>
      {data?.postBuildAvailable && (form.mode === 'publish' || form.mode === 'deploy') && <label className="grid gap-1 text-sm">Publication<PillPicker ariaLabel="Publication" variant="field" disabled={busy} value={form.publicationMethod ?? 'destination'} onChange={value => setForm({...form,publicationMethod:value as 'destination'|'recipe'})} options={[...(data.publicationAvailable ? [{value:'destination',label:'Configured destination'}] : []),{value:'recipe',label:'Recipe function'}]} /></label>}
      <label className="grid gap-1 text-sm">Build environment<Input value={form.environment ?? ''} placeholder="Project default" maxLength={128} pattern="[a-zA-Z0-9_.-]*" disabled={busy} onChange={event => setForm({ ...form, environment: event.target.value })} /></label>
      <p className="text-sm text-muted-foreground">Release variables and secret versions are captured when these settings are saved. Environment values override project defaults by name.</p>
      {data?.variablesChanged && form.mode !== 'disabled' && <p role="status" className="text-sm">Release variables or secret versions have changed. Save settings to apply them.</p>}
      {!!configuration?.publicationSecretNames?.length && <p className="text-sm text-muted-foreground">Publication secrets: {configuration.publicationSecretNames.join(', ')}</p>}
      {!!configuration?.deploymentSecretNames?.length && <p className="text-sm text-muted-foreground">Deployment secrets: {configuration.deploymentSecretNames.join(', ')}</p>}
      {!!configuration?.secretNames?.length && <p className="text-sm text-muted-foreground">Build secrets: {configuration.secretNames.join(', ')}</p>}
      {!!configuration?.variableNames?.length && <p className="text-sm text-muted-foreground">Build variables: {configuration.variableNames.join(', ')}</p>}
      <label className="grid gap-1 text-sm">Recipe<Input value={form.recipe} required maxLength={1024} disabled={busy} onChange={event => setForm({ ...form, recipe: event.target.value })} /></label>
      <label className="grid gap-1 text-sm">Platform<Input value={form.platform} required maxLength={128} disabled={busy} onChange={event => setForm({ ...form, platform: event.target.value })} /></label>
      <label className="grid gap-1 text-sm">Required checks<Input value={checks} placeholder="test, lint" disabled={busy} onChange={event => setChecks(event.target.value)} /></label>
      <div><Button type="submit" size="sm" disabled={busy || !dirty}>Save settings</Button></div>
    </form>}
    {data?.configuration && !form && <p className="text-sm text-muted-foreground">Publication settings are managed by this installation.</p>}
    {!!data?.builds.length && <>
      <h3 className="text-sm font-medium">Recent builds</h3>
      <DividedList>{data.builds.map(build => <DetailRow key={build.id} icon={<Package size={16} />} title={stateLabel[build.state]} meta={<code title={build.source.commit_sha}>{build.source.commit_sha.slice(0, 12)}</code>}>
        <details onToggle={event => { if (event.currentTarget.open) void show(build.id); }}>
          <summary className="cursor-pointer text-sm">Build details</summary>
          {details[build.id] ? <div className="mt-2 grid gap-2 text-sm">
            <code className="break-all">{details[build.id].build.source.commit_sha}</code>
            {details[build.id].result?.outcome.checks?.map(check => <p key={check.name}>{check.name}: {check.passed ? 'Passed' : 'Failed'}</p>)}
            {details[build.id].result?.outcome.code && <p>Failure: {details[build.id].result?.outcome.code}</p>}
            {details[build.id].result?.outcome.artifacts?.map(artifact => <p key={artifact.name}><a className="underline underline-offset-4" href={artifactDownload(orgId, projectId, build.id, artifact.sha256)} download={artifact.name.split('/').pop()}>{artifact.name}</a> · {artifact.size.toLocaleString()} bytes</p>)}
            {details[build.id].actions?.map(action => <p key={action.id}>{action.phase === 'publication' ? 'Publication' : 'Deployment'} {action.state} · attempt {action.attempt}{action.failure_code ? ` · ${action.failure_code.replaceAll('_', ' ')}` : ''}</p>)}
            {details[build.id].publications.map(publication => <p key={publication.id}>Publication {publication.state}{publication.failure_code ? ` · ${publication.failure_code.replaceAll('_', ' ')}` : ''}</p>)}
          </div> : <p role="status" className="mt-2 text-sm text-muted-foreground">Loading details…</p>}
        </details>
      </DetailRow>)}</DividedList>
    </>}
    {data?.available && data.builds.length === 0 && <p className="text-sm text-muted-foreground">No builds yet.</p>}
  </div>;
}
