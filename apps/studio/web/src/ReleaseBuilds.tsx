import { navigateReleases } from './release-changes';
import { Field, formClass } from './admin/AdminControls';
import { useEffect, useRef, useState } from 'react';
import { Package, X } from 'lucide-react';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { EmptyList } from './components/EmptyList';
import { PillPicker } from './components/PillPicker';
import { Badge } from './components/ui/badge';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';
import { ListToolbar } from './components/ListToolbar';
import { SearchInput } from './components/SearchInput';
import { loadReleases, saveReleaseSettings, loadBuildDetails, artifactDownload, type ReleaseOverview, type ReleaseConfiguration, type BuildSettings, type BuildDetails } from './managed-releases';

const stateLabel = { queued: 'Queued', running: 'Building', succeeded: 'Build passed', failed: 'Build failed' };
function editable(config: ReleaseConfiguration | null, canCreate = false): BuildSettings | null {
  if (!config && canCreate) return { mode: 'disabled', recipe: 'release.json', platform: 'linux/amd64', requiredChecks: ['test'], expectedRevision: 0, environment: '' };
  return config ? {
    mode: config.mode, publicationMethod: config.publicationMethod ?? 'destination', recipe: config.recipe, platform: config.platform, requiredChecks: config.requiredChecks, expectedRevision: config.revision, environment: config.environment ?? '',
  } : null;
}

export function ReleaseBuilds({ orgId, projectId, selected = null }: { orgId: string; projectId: string; selected?: string | null }) {
  const [data, setData] = useState<ReleaseOverview | null>(null);
  const [form, setForm] = useState<BuildSettings | null>(null);
  const [checks, setChecks] = useState('');
  const [details, setDetails] = useState<Record<string, BuildDetails>>({});
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [statuses, setStatuses] = useState<string[]>([]);
  const alive = useRef(true);
  const dirtyState = useRef(false);
  function accept(value: ReleaseOverview, replaceForm = true) {
    const next = value.configurationEditable === false ? null : editable(value.available ? value.configuration : null, value.available && !!value.source);
    setData(value); if (replaceForm || value.configurationEditable === false) { setForm(next); setChecks(next?.requiredChecks.join(', ') ?? ''); }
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
  dirtyState.current = dirty;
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
        if (!control.signal.aborted) { accept(value, !dirtyState.current); setDetails(Object.fromEntries(refreshed)); setError(''); }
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
  useEffect(() => { if (selected) void show(selected); }, [orgId, projectId, selected]);
  const builds = (data?.builds ?? []).filter(build => (!statuses.length || statuses.includes(build.state))
    && [build.id, build.source.commit_sha, build.source.branch_ref, stateLabel[build.state]].some(value => value.toLowerCase().includes(query.trim().toLowerCase())));
  const close = () => { setNotice(''); setSettingsOpen(false); navigateReleases(projectId, { build: null }); };
  const detail = selected ? details[selected] : null;
  return <section className="release-workspace" aria-label="Builds" aria-busy={busy}>
    {error && <div className="release-notice" role="alert"><span>{error}</span><Button variant="outline" size="sm" disabled={busy} onClick={() => { void refresh(); if (selected) void show(selected); }}>Try again</Button></div>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {settingsOpen ? <>
      <header className="release-detail-header"><h2 className="text-lg font-semibold">Build settings</h2><Button variant="ghost" size="icon-sm" aria-label="Close build settings" onClick={close}><X size={16} /></Button></header>
    {form && <form aria-label="Build settings" className={formClass} onSubmit={event => { event.preventDefault(); void save(); }}>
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
    </> : selected ? <>
      <header className="release-detail-header"><div><h2 className="text-lg font-semibold">{detail ? stateLabel[detail.build.state] : 'Build details'}</h2><div className="release-metadata"><code>{selected.slice(0, 12)}</code>{detail && <span>{detail.build.source.branch_ref.replace('refs/heads/', '')}</span>}</div></div><Button variant="ghost" size="icon-sm" aria-label="Close build details" onClick={close}><X size={16} /></Button></header>
      {detail ? <BuildResult detail={detail} orgId={orgId} projectId={projectId} /> : !error && <p role="status" className="text-sm text-muted-foreground">Loading build…</p>}
    </> : <>
      <ListToolbar search={<SearchInput label="Search builds" value={query} onChange={setQuery} />} filters={[
        { ariaLabel: 'Filter build status', singularLabel: 'Status', pluralLabel: 'Statuses', values: statuses, onChange: setStatuses, options: Object.entries(stateLabel).map(([value, label]) => ({ value, label })) },
      ]} actions={form && <Button variant="outline" size="sm" onClick={() => setSettingsOpen(true)}>Build settings</Button>} />
      {!data && !error && <p role="status" className="text-sm text-muted-foreground">Loading builds…</p>}
      {data && !data.available && <EmptyList message="Releases aren’t configured for this project." />}
      {data?.available && !data.configuration && !data.source && <EmptyList message="Select a source repository to set up releases." action={{ label: 'Open Source', onClick: () => { window.location.hash = `settings/projects/${encodeURIComponent(projectId)}/source`; } }} />}
      {data?.available && data.source && <p className="text-sm text-muted-foreground">{data.source.name} · {data.source.branch}</p>}
      {data?.configurationEditable !== false && data?.variablesChanged && <p role="status" className="text-sm">Build settings have changed. Open Build settings to apply them.</p>}
      {data?.available && data.configuration && !form && <p className="text-sm text-muted-foreground">Build settings are managed by this installation.</p>}
      {!!builds.length && <Table aria-label="Build history" className="release-table" surface="plain"><TableHeader><TableRow><TableHead>Build</TableHead><TableHead>Status</TableHead><TableHead>Branch</TableHead><TableHead>Commit</TableHead></TableRow></TableHeader><TableBody>{builds.map(build => <TableRow key={build.id} onClick={() => navigateReleases(projectId, { build: build.id })}>
        <TableCell><Button variant="ghost" className="release-table-title" onClick={event => { event.stopPropagation(); navigateReleases(projectId, { build: build.id }); }}><Package size={16} /><span>Build {build.id.slice(0, 12)}</span></Button></TableCell>
        <TableCell><Badge variant={build.state === 'failed' ? 'destructive' : 'secondary'}>{stateLabel[build.state]}</Badge></TableCell>
        <TableCell><span className="release-branch">{build.source.branch_ref.replace('refs/heads/', '')}</span></TableCell><TableCell><code title={build.source.commit_sha}>{build.source.commit_sha.slice(0, 12)}</code></TableCell>
      </TableRow>)}</TableBody></Table>}
      {data?.available && (data.configuration || data.source) && builds.length === 0 && <EmptyList message={(data.builds?.length ?? 0) > 0 ? 'No builds match your filters.' : configuration?.mode === 'disabled' ? 'Builds are off.' : 'No builds yet.'} />}
    </>}
  </section>;
}

function BuildResult({ detail, orgId, projectId }: { detail: BuildDetails; orgId: string; projectId: string }) {
  const result = detail.result?.outcome;
  return <div className="release-build-result">
    <section aria-label="Build source" className="grid gap-2"><h3 className="text-sm font-medium">Source</h3><code className="text-xs break-all">{detail.build.source.commit_sha}</code></section>
    {!!result?.checks?.length && <section aria-label="Build checks" className="grid gap-2"><h3 className="text-sm font-medium">Checks</h3>{result.checks.map(check => <p className="text-sm" key={check.name}>{check.name}: {check.passed ? 'Passed' : 'Failed'}</p>)}</section>}
    {result?.code && <p role="status" className="text-sm text-destructive">Failure: {result.code}</p>}
    {!!result?.artifacts?.length && <section aria-label="Build artifacts" className="grid gap-2"><h3 className="text-sm font-medium">Artifacts</h3>{result.artifacts.map(artifact => <p className="text-sm" key={artifact.name}><a className="underline underline-offset-4" href={artifactDownload(orgId, projectId, detail.build.id, artifact.sha256)} download={artifact.name.split('/').pop()}>{artifact.name}</a><span className="text-muted-foreground"> · {artifact.size.toLocaleString()} bytes</span></p>)}</section>}
    {!!(detail.actions?.length || detail.publications.length) && <section aria-label="Publication and deployment" className="grid gap-2"><h3 className="text-sm font-medium">Publication and deployment</h3>
      {detail.actions?.map(action => <p className="text-sm" key={action.id}>{action.phase === 'publication' ? 'Publication' : 'Deployment'} {action.state} · attempt {action.attempt}{action.failure_code ? ` · ${action.failure_code.replaceAll('_', ' ')}` : ''}</p>)}
      {detail.publications.map(publication => <p className="text-sm" key={publication.id}>Publication {publication.state}{publication.failure_code ? ` · ${publication.failure_code.replaceAll('_', ' ')}` : ''}</p>)}
    </section>}
  </div>;
}
