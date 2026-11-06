import type { ReleaseChange } from './release-changes';
import { Field, formClass } from './admin/AdminControls';
import { useEffect, useId, useRef, useState } from 'react';
import { Package } from 'lucide-react';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { EmptyList } from './components/EmptyList';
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

export function ReleaseBuilds({ orgId, projectId, change }: { orgId: string; projectId: string; change?: ReleaseChange | null }) {
  const [data, setData] = useState<ReleaseOverview | null>(null);
  const [form, setForm] = useState<BuildSettings | null>(null);
  const [checks, setChecks] = useState('');
  const [details, setDetails] = useState<Record<string, BuildDetails>>({});
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const settingsId = useId();
  const alive = useRef(true);
  function accept(value: ReleaseOverview, replaceForm = true) {
    const next = value.configurationEditable === false ? null : editable(value.available ? value.configuration : null, value.available && !!value.source);
    setData(value); if (replaceForm) { setForm(next); setChecks(next?.requiredChecks.join(', ') ?? ''); }
  }
  useEffect(() => {
    alive.current = true;
    const controller = new AbortController();
    loadReleases(orgId, projectId, controller.signal).then(value => { if (alive.current && !controller.signal.aborted) accept(value); })
      .catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => { alive.current = false; controller.abort(); };
  }, [orgId, projectId]);
  async function refresh() {
    if (busy) return;
    setBusy(true); setError(''); setNotice('');
    try {
      const [value, refreshed] = await Promise.all([loadReleases(orgId, projectId), Promise.all(Object.keys(details).map(async id => [id, await loadBuildDetails(orgId, projectId, id)] as const))]);
      if (alive.current) { accept(value, !dirty); setDetails(Object.fromEntries(refreshed)); }
    }
    catch (failure) { if (alive.current) setError((failure as Error).message); }
    finally { if (alive.current) setBusy(false); }
  }
  const configuration = data?.configuration;
  const dirty = !!(form && (!configuration ? form.mode !== 'disabled' : (form.mode !== configuration.mode || form.recipe !== configuration.recipe || (form.publicationMethod ?? 'destination') !== (configuration.publicationMethod ?? 'destination') || form.platform !== configuration.platform || (form.environment ?? '') !== (configuration.environment ?? '') || (form.mode !== 'disabled' && data?.variablesChanged) || JSON.stringify(checks.split(',').map(value => value.trim()).filter(Boolean)) !== JSON.stringify(configuration.requiredChecks))));
  const detailIds = Object.keys(details).join(',');
  useEffect(() => {
    const control = new AbortController();
    const poll = async () => {
      if (document.hidden || busy) return;
      try {
        const [value, refreshed] = await Promise.all([
          loadReleases(orgId, projectId, control.signal),
          Promise.all(detailIds.split(',').filter(Boolean).map(async id => [id, await loadBuildDetails(orgId, projectId, id)] as const)),
        ]);
        if (!control.signal.aborted) { accept(value, false); setDetails(Object.fromEntries(refreshed)); }
      } catch (failure) { if (!control.signal.aborted) setError((failure as Error).message); }
    };
    const timer = window.setInterval(() => void poll(), 5000);
    document.addEventListener('visibilitychange', poll);
    return () => { control.abort(); clearInterval(timer); document.removeEventListener('visibilitychange', poll); };
  }, [orgId, projectId, busy, detailIds]);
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
  const repository = data?.configuration?.source.repositoryId ?? data?.source?.repositoryId;
  const builds = (data?.builds ?? []).filter(build => !change || (repository === change.repositoryId && build.source.commit_sha === (change.mergeSha ?? change.headSha)));
  return <section className="grid gap-4 release-builds" aria-label={change ? 'Release activity' : 'Builds'} aria-busy={busy}>
    <div className="flex flex-wrap items-center justify-between gap-2"><h2 className="text-sm font-medium">{change ? 'Release activity' : 'Builds'}</h2><div className="flex gap-2">
      <Button variant="ghost" size="sm" disabled={busy} onClick={() => void refresh()}>Refresh</Button>
      {form && <Button variant="outline" size="sm" aria-expanded={settingsOpen} aria-controls={settingsId} onClick={() => setSettingsOpen(open => !open)}>Build settings</Button>}
    </div></div>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {!data && !error && <p role="status" className="text-sm text-muted-foreground">Loading…</p>}
    {data && !data.available && <EmptyList message="Releases aren’t configured for this project." />}
    {data?.available && !data.configuration && !data.source && <EmptyList message="Select a source repository to set up releases." action={{ label: 'Open Source', onClick: () => { window.location.hash = `settings/projects/${encodeURIComponent(projectId)}/source`; } }} />}
    {data?.available && data.source && <p className="text-sm text-muted-foreground">{data.source.name} · {data.source.branch}</p>}
    {data?.configurationEditable !== false && data?.variablesChanged && !settingsOpen && <p role="status" className="text-sm">Build settings have changed. Open Build settings to apply them.</p>}
    {form && settingsOpen && <form id={settingsId} aria-label="Build settings" className={formClass} onSubmit={event => { event.preventDefault(); void save(); }}>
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
      <div className="settings-form-actions"><Button type="submit" size="sm" disabled={busy || !dirty}>Save settings</Button>{dirty && <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={() => { setForm(editable(data?.configuration ?? null, !!data?.source)); setChecks(data?.configuration?.requiredChecks.join(', ') ?? 'test'); }}>Discard changes</Button>}</div>
    </form>}
    {data?.available && data.configuration && !form && <p className="text-sm text-muted-foreground">Build settings are managed by this installation.</p>}
    {!!builds.length && <>
      <DividedList>{builds.map(build => <DetailRow key={build.id} icon={<Package size={16} />} title={stateLabel[build.state]} meta={<code title={build.source.commit_sha}>{build.source.commit_sha.slice(0, 12)}</code>}>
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
    {data?.available && (data.configuration || data.source) && builds.length === 0 && !settingsOpen && <EmptyList message={configuration?.mode === 'disabled' ? 'Builds are off.' : change ? 'No build recorded for this revision yet.' : 'No builds yet.'} />}
  </section>;
}
