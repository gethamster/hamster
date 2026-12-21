import { RunnerHealth } from "./RunnerHealth";
import { SettingsActions, SettingsRow, SettingsStatus } from './components/SettingsSection';
import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { useAuth } from './auth/AuthBoundary';
import { request } from './api';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { Textarea } from './components/ui/textarea';
import { Checkbox } from './components/ui/checkbox';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PanelAddAction } from './components/PanelAddAction';
import { SettingsSkeleton } from './components/SettingsSkeleton';
import { Field, Choice, formClass, reloadWarning } from './admin/AdminControls';
import { DetailRow } from './components/DetailRow';
import { DividedList } from './components/DividedList';
import { ConfirmInline } from './components/ConfirmInline';
import { isAccessRefusal, isTransientError, userMessage } from './api-errors.mjs';
import { runAction } from './run-action';
import { useRefreshOnReturn } from './hooks/useRefreshOnReturn';
import type { ProviderConnection } from './provider-connections';
import { ArrowDown, ArrowUp } from 'lucide-react';

type Kind = 'networks' | 'builds';
const path = (kind: Kind) => `/api/v1/infrastructure/${kind}`;
const connectionStates = { active: 'Connected', pending: 'Connecting…', error: 'Connection failed', revoking: 'Disconnecting…' };
export function Infrastructure({ kind, heading, onOpenNetworks }: { kind: Kind; heading?: string; onOpenNetworks?: () => void }) {
  const [rows, setRows] = useState<ProviderConnection[]>([]);
  const [networks, setNetworks] = useState<ProviderConnection[]>([]);
  const operation = useRef(crypto.randomUUID());
  const mounted = useRef(false);
  const [adding, setAdding] = useState(false);
  const [name, setName] = useState('');
  const [network, setNetwork] = useState('');
  const [port, setPort] = useState('2345');
  const [concurrency, setConcurrency] = useState('1');
  const [platforms, setPlatforms] = useState<string[]>(['linux/amd64']);
  const [editing, setEditing] = useState<string>();
  const [address, setAddress] = useState('');
  const [clientKey, setClientKey] = useState('');
  const [native, setNative] = useState(false);
  const [nativeFields, setNativeFields] = useState<Record<string,string>>({nativePort:'22'});
  const [sshKey, setSshKey] = useState('');
  const [knownHosts, setKnownHosts] = useState('');
  const [projects, setProjects] = useState<string[]>([]);
  const { session } = useAuth();
  const [error, setError] = useState('');
  const [loadError, setLoadError] = useState('');
  const [retryable, setRetryable] = useState(false);
  const [refused, setRefused] = useState(false);
  const errorId = useId();
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [removing, setRemoving] = useState<string>();
  const title = heading ?? (kind === 'networks' ? 'Networks' : 'Build providers');
  const reload = useCallback(async (signal?: AbortSignal) => {
    const [data, available] = await Promise.all([
      request<{ connections: ProviderConnection[] }>(path(kind), { signal }),
      kind === 'builds' ? request<{connections: ProviderConnection[]}>(path('networks'), { signal }) : Promise.resolve(null),
    ]);
    if (!mounted.current || signal?.aborted) return;
    setRows(data.connections); setNetworks(available?.connections ?? []);
    setLoaded(true); setLoadError(''); setRefused(false);
  }, [kind]);
  function loadFailed(failure: unknown) {
    setLoadError(userMessage(failure)); setRetryable(isTransientError(failure));
    if (isAccessRefusal(failure)) { setRefused(true); setRows([]); setLoaded(false); setAdding(false); setEditing(undefined); setRemoving(undefined); }
  }
  async function load(signal?: AbortSignal) {
    setLoadError('');
    try { await reload(signal); } catch (failure) { if (mounted.current && !signal?.aborted) loadFailed(failure); }
  }
  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    void load(controller.signal);
    return () => { mounted.current = false; controller.abort(); };
  }, [reload]);
  useRefreshOnReturn(() => {
    if (loaded && !busy) void reload().catch(failure => { if (mounted.current && isAccessRefusal(failure)) loadFailed(failure); });
  });
  async function reloadAfterChange() {
    try { await reload(); }
    catch (failure) {
      if (!mounted.current) return;
      if (isAccessRefusal(failure)) loadFailed(failure);
      else reloadWarning(title.toLowerCase(), 'infrastructure:reload', failure);
    }
  }
  function clearCredentials() { setClientKey(''); setAddress(''); setSshKey(''); setKnownHosts(''); }
  function cancel() { setAdding(false); setError(''); clearCredentials(); }
  async function save() {
    if (busy) return;
    let key: unknown;
    if (kind === 'networks') {
      try { key = JSON.parse(clientKey); }
      catch { setError('Enter the saved client key as JSON.'); return; }
    }
    setBusy(true); setError('');
    try {
      const config = kind === 'networks' ? {} : { network, concurrency: Number(concurrency), platforms, daggerPort: Number(port), ...(native ? {...nativeFields,nativePort:Number(nativeFields.nativePort)} : {}) };
      const secrets = kind === 'networks' ? {address,client_key:key} : native ? {ssh_key:sshKey,known_hosts:knownHosts} : {};
      const outcome = await runAction(() => request(path(kind), { method: 'POST', body: JSON.stringify({ operationId: operation.current, name, configuration: config, secrets, projects: kind === 'builds' ? projects : [] }) }), {
        onFormError: setError, onUncertain: setError,
      });
      if (outcome !== 'ok' || !mounted.current) return;
      setAdding(false); clearCredentials(); await reloadAfterChange();
    } finally { if (mounted.current) setBusy(false); }
  }
  async function revoke(row: ProviderConnection) {
    if (busy) return;
    setBusy(true); setError('');
    try {
      const outcome = await runAction(() => request(`${path(kind)}/${row.id}/revoke`, { method: 'POST', body: JSON.stringify({revision: row.revision}) }), { toastId: 'infrastructure:disconnect', onUncertain: setError });
      if (outcome === 'ok' && mounted.current) { setRemoving(undefined); await reloadAfterChange(); }
    } finally { if (mounted.current) setBusy(false); }
  }
  const availableNetworks = networks.filter(item => item.state === 'active');
  const missingNetwork = loaded && kind === 'builds' && !availableNetworks.length;
  return <section className="grid gap-5" aria-label={title} aria-busy={busy || (!loaded && !loadError)}>
    <PanelContentHeader title={title} actions={!refused && <PanelAddAction label={kind === 'networks' ? 'Add network' : 'Add provider'} open={adding} disabled={busy || !loaded || missingNetwork}
      onToggle={() => { if (adding) cancel(); else { operation.current = crypto.randomUUID(); setAdding(true); setError(''); } }} />} />
    {loadError && <div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-destructive"><p>{loadError}</p>{retryable && <Button variant="secondary" size="sm" onClick={() => void load()}>Try again</Button>}</div>}
    {!loaded && !loadError && <SettingsSkeleton label={`Loading ${title.toLowerCase()}…`} rows={2} />}
    {!refused && loaded && <>
      {missingNetwork && <SettingsStatus label="Connect a network before adding a build provider" action={onOpenNetworks && <Button type="button" size="sm" variant="secondary" onClick={onOpenNetworks}>Open networks</Button>} />}
      {adding && <form aria-label={kind === 'networks' ? 'Add network' : 'Add build provider'} aria-describedby={error ? errorId : undefined} className={formClass} onSubmit={event => { event.preventDefault(); void save(); }}>
        <fieldset disabled={busy}>
          <Field label="Name"><Input required autoFocus value={name} maxLength={120} onChange={event => setName(event.target.value)} /></Field>
          {kind === 'networks' ? <>
            <Field label="Address"><Input required type="password" value={address} autoComplete="off" onChange={event => setAddress(event.target.value)} /></Field>
            <Field label="Client key"><Textarea aria-label="Client key" required rows={5} value={clientKey} autoComplete="off" spellCheck={false} onChange={event => { setClientKey(event.target.value); setError(''); }} /></Field>
            <p className="text-sm text-muted-foreground">Paste the saved Tailcat client key file. Allow its public key on the build machine.</p>
          </> : <>
            <Choice label="Network" value={network} items={availableNetworks.map(item => ({id:item.id,name:item.name}))} onValueChange={setNetwork} />
            <Field label="Dagger port"><Input required type="number" min={1} max={65535} value={port} onChange={event => setPort(event.target.value)} /></Field>
            <CapacityFields concurrency={concurrency} setConcurrency={setConcurrency} platforms={platforms} setPlatforms={setPlatforms} native={native} />
            <SettingsRow label="Projects" control={<fieldset className="grid gap-2"><legend className="sr-only">Projects</legend>{session.projects.map(project => <label key={project.id} className="flex items-center gap-2"><Checkbox checked={projects.includes(project.id)} onCheckedChange={checked => setProjects(checked ? [...projects,project.id] : projects.filter(id => id !== project.id))} />{project.name}</label>)}</fieldset>} />
            <SettingsRow label="Compile macOS ARM64 artifacts over SSH" control={<Checkbox aria-label="Compile macOS ARM64 artifacts over SSH" checked={native} onCheckedChange={checked => { setNative(checked); setPlatforms(checked ? [...platforms.filter(item => item !== 'darwin/arm64'), 'darwin/arm64'] : platforms.filter(item => item !== 'darwin/arm64')); }} />} />
            {native && <>
              {Object.entries({nativePort:'SSH port',sshUser:'Build account',sshHostAlias:'SSH host name',workRoot:'Build directory',workerPath:'Releases executable',workerSha256:'Releases SHA-256',adapter:'Native adapter',adapterSha256:'Adapter SHA-256',nativeCache:'Native cache directory'}).map(([field,label]) => <Field key={field} label={label}><Input required value={nativeFields[field] ?? ''} onChange={event => setNativeFields({...nativeFields,[field]:event.target.value})} /></Field>)}
              <Field label="SSH private key"><Textarea aria-label="SSH private key" required rows={4} value={sshKey} autoComplete="off" spellCheck={false} onChange={event => setSshKey(event.target.value)} /></Field>
              <Field label="Known host"><Textarea aria-label="Known host" required rows={3} value={knownHosts} spellCheck={false} onChange={event => setKnownHosts(event.target.value)} /></Field>
            </>}
          </>}
          {error && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
          <SettingsActions busy={busy} onCancel={cancel} />
        </fieldset>
      </form>}
      {!adding && error && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
      <DividedList card>{rows.map(row => {
        const builtIn = (row.configuration as Record<string, unknown>).builtIn === true;
        const meta = builtIn ? `${connectionStates[row.state]} · Hosted` : connectionStates[row.state];
        return <DetailRow icon={null} key={row.id} title={row.name} meta={meta} actions={<>
        {kind === 'builds' && <Button size="sm" variant="secondary" disabled={busy || row.state !== 'active'} aria-expanded={editing === row.id} onClick={() => {setEditing(editing === row.id ? undefined : row.id); setRemoving(undefined); setError('');}}>Settings</Button>}
        {!builtIn && <Button size="sm" variant="secondary" disabled={busy || row.state === 'revoking'} aria-expanded={removing === row.id} onClick={() => {setRemoving(removing === row.id ? undefined : row.id); setEditing(undefined); setError('');}}>Disconnect</Button>}
      </>} panel={removing === row.id ? <ConfirmInline label={`Disconnect ${row.name}`} message={`Disconnect ${row.name}?`} confirmLabel="Disconnect" busy={busy} onConfirm={() => void revoke(row)} onCancel={() => {setRemoving(undefined);setError('');}} /> : editing === row.id ? <ProviderCapacity key={row.revision} row={row} saved={async () => {setEditing(undefined); await reloadAfterChange();}} onCancel={() => setEditing(undefined)} /> : undefined} />;
      })}</DividedList>
      {!adding && !rows.length && !missingNetwork && <SettingsStatus label={`No ${kind === 'networks' ? 'networks' : 'build providers'} connected`} />}
      {kind === "builds" && <RunnerHealth />}
    </>}
  </section>;
}

const targets = ['linux/amd64', 'linux/arm64', 'darwin/arm64'];
function CapacityFields({concurrency, setConcurrency, platforms, setPlatforms, native}: {
  concurrency:string; setConcurrency:(value:string) => void; platforms:string[]; setPlatforms:(values:string[]) => void; native:boolean;
}) {
  return <>
    <Field label="Concurrent jobs"><Input required type="number" min={1} max={32} value={concurrency} onChange={event => setConcurrency(event.target.value)} /></Field>
    <SettingsRow label="Target platforms" control={<fieldset className="grid gap-2"><legend className="sr-only">Target platforms</legend>{targets.filter(target => native || target !== 'darwin/arm64').map(target => <label key={target} className="flex items-center gap-2"><Checkbox checked={platforms.includes(target)} onCheckedChange={checked => setPlatforms(checked ? [...platforms,target] : platforms.filter(value => value !== target))} />{target}</label>)}</fieldset>} />
  </>;
}
function ProviderCapacity({row, saved, onCancel}: {row:ProviderConnection;saved:() => Promise<void>;onCancel:()=>void}) {
  const native = !!row.configuration.nativePort;
  const configured = row.configuration.platforms;
  const [platforms, setPlatforms] = useState<string[]>(Array.isArray(configured) ? configured : native ? ['linux/amd64','darwin/arm64'] : ['linux/amd64']);
  const [concurrency, setConcurrency] = useState(String(row.configuration.concurrency ?? 1));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const errorId = useId();
  async function save() {
    if (busy) return;
    setBusy(true); setError('');
    try {
      const outcome = await runAction(() => request(`${path('builds')}/${row.id}`, {method:'PUT',body:JSON.stringify({revision:row.revision,concurrency:Number(concurrency),platforms})}), {onFormError:setError,onUncertain:setError});
      if (outcome === 'ok') await saved();
    } finally {setBusy(false);}
  }
  return <form className={formClass} aria-label={`Settings for ${row.name}`} aria-describedby={error ? errorId : undefined} onSubmit={event => {event.preventDefault(); void save();}}>
    <fieldset disabled={busy}>
      <CapacityFields concurrency={concurrency} setConcurrency={setConcurrency} platforms={platforms} setPlatforms={setPlatforms} native={native} />
      {error && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
      <SettingsActions busy={busy} onCancel={onCancel} />
    </fieldset>
  </form>;
}

type BuildSelection = {connectionId:string|null;connectionIds?:string[];connections:{id:string;name:string;state?:string}[]};
export function BuildConnection({ org, project, heading = 'Build providers' }: { org: string; project: string; heading?: string }) {
  const endpoint = `/api/v1/organizations/${encodeURIComponent(org)}/projects/${encodeURIComponent(project)}/build-connection`;
  const [data, setData] = useState<BuildSelection | null>(null);
  const [loadError, setLoadError] = useState('');
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const [retryable, setRetryable] = useState(false);
  const [busy, setBusy] = useState(false);
  const [adding, setAdding] = useState(false);
  const [provider, setProvider] = useState('');
  const errorId = useId();
  const controller = useRef<AbortController | null>(null);
  const saving = useRef(false);
  const load = useCallback(async (signal: AbortSignal) => {
    setLoading(true); setLoadError('');
    try {
      const next = await request<BuildSelection>(endpoint, { signal });
      if (!signal.aborted) { setData(next); setRetryable(false); }
    } catch (failure) {
      if (!signal.aborted) { setLoadError(userMessage(failure)); setRetryable(isTransientError(failure)); }
    } finally { if (!signal.aborted) setLoading(false); }
  }, [endpoint]);
  useEffect(() => {
    const current = new AbortController(); controller.current = current;
    setData(null); setAdding(false); setProvider(''); setError(''); setBusy(false); saving.current = false;
    void load(current.signal);
    return () => current.abort();
  }, [load]);
  const selected = data?.connectionIds ?? (data?.connectionId ? [data.connectionId] : []);
  const available = (data?.connections ?? []).filter(connection => !selected.includes(connection.id) && (!connection.state || connection.state === 'active'));
  function cancel() { setAdding(false); setProvider(''); setError(''); }
  async function change(connectionIds: string[]) {
    const signal = controller.current?.signal;
    if (!signal || signal.aborted || saving.current) return;
    saving.current = true; setBusy(true); setError('');
    try {
      const next = await request<BuildSelection>(endpoint, { method: 'PUT', body: JSON.stringify({ connectionIds }), signal });
      if (!signal.aborted) { setData(next); cancel(); }
    } catch (failure) {
      if (!signal.aborted) {
        if (isAccessRefusal(failure)) { setData(null); setAdding(false); setLoadError(userMessage(failure)); setRetryable(false); }
        else setError(userMessage(failure));
      }
    } finally { if (!signal.aborted) { saving.current = false; setBusy(false); } }
  }
  function move(index: number, direction: number) {
    if (index + direction < 0 || index + direction >= selected.length) return;
    const next = [...selected];
    [next[index], next[index + direction]] = [next[index + direction], next[index]];
    void change(next);
  }
  return <section className="grid min-w-0 gap-5" aria-label="Build providers" aria-busy={busy || loading}>
    <PanelContentHeader title={heading} actions={(!loadError || data) && <PanelAddAction label="Add provider" open={adding} disabled={busy || loading || !data || (!adding && (!available.length || selected.length >= 32))} onToggle={() => { if (adding) cancel(); else { setError(''); setAdding(true); } }} />} />
    {loadError && <div className="grid justify-items-start gap-3"><p role="alert" className="text-sm text-destructive">{loadError}</p>{retryable && <Button variant="secondary" size="sm" disabled={loading} onClick={() => { if (controller.current) void load(controller.current.signal); }}>Try again</Button>}</div>}
    {loading && !data && <SettingsSkeleton label="Loading build providers…" rows={1} />}
    {adding && <form aria-label="Add build provider" aria-describedby={error ? errorId : undefined} className={formClass} onSubmit={event => { event.preventDefault(); if (provider) void change([...selected, provider]); }}>
      <Choice label="Provider" empty="Choose provider" disabled={busy} value={provider} onValueChange={setProvider} items={available} />
      {error && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
      <SettingsActions busy={busy} disabled={!provider} submitLabel="Add" busyLabel="Adding…" onCancel={cancel} />
    </form>}
    {!!selected.length && <>
      <DividedList card>{selected.map((id, index) => {
        const connection = data?.connections.find(connection => connection.id === id);
        const name = connection?.name ?? 'Disconnected provider';
        const status = connection?.state && connection.state !== 'active' ? connectionStates[connection.state as keyof typeof connectionStates] ?? 'Disconnected' : !connection ? 'Disconnected' : '';
        const meta = [selected.length > 1 ? `Priority ${index + 1}` : '', status].filter(Boolean).join(' · ');
        return <DetailRow key={id} title={name} meta={meta} actions={<>
          {selected.length > 1 && <>
            <Button type="button" size="icon-sm" variant="ghost" disabled={busy || index === 0} aria-label={`Move ${name} earlier`} title="Higher priority" onClick={() => move(index, -1)}><ArrowUp aria-hidden="true" /></Button>
            <Button type="button" size="icon-sm" variant="ghost" disabled={busy || index === selected.length - 1} aria-label={`Move ${name} later`} title="Lower priority" onClick={() => move(index, 1)}><ArrowDown aria-hidden="true" /></Button>
          </>}
          <Button type="button" size="sm" variant="ghost" disabled={busy} aria-label={`Remove ${name}`} onClick={() => void change(selected.filter(value => value !== id))}>Remove</Button>
        </>} />;
      })}</DividedList>
    </>}
    {data && !selected.length && !adding && <SettingsStatus label="Installation default" description={!available.length ? 'No build providers are available for this project.' : undefined} />}
    {error && !adding && <p role="alert" className="text-sm text-destructive">{error}</p>}
  </section>;
}
