import { SettingsActions } from './components/SettingsSection';
import { useEffect, useId, useRef, useState } from 'react';
import { useAuth } from './auth/AuthBoundary';
import { request } from './api';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { Field, Choice, formClass } from './admin/AdminControls';
import { DetailRow } from './components/DetailRow';
import { DividedList } from './components/DividedList';
import { ConfirmInline } from './components/ConfirmInline';
import { toast } from './components/ui/sonner';
import { userMessage } from './api-errors.mjs';
import type { ProviderConnection } from './provider-connections';

type Kind = 'networks' | 'builds';
const path = (kind: Kind) => `/api/v1/infrastructure/${kind}`;
export function Infrastructure({ kind }: { kind: Kind }) {
  const [rows, setRows] = useState<ProviderConnection[]>([]);
  const [networks, setNetworks] = useState<ProviderConnection[]>([]);
  const operation = useRef(crypto.randomUUID());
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
  const errorId = useId();
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [removing, setRemoving] = useState<string>();
  async function reload() {
    const data = await request<{ connections: ProviderConnection[] }>(path(kind));
    setRows(data.connections);
    if (kind === 'builds') setNetworks((await request<{connections: ProviderConnection[]}>(path('networks'))).connections);
    setLoaded(true);
  }
  useEffect(() => { let alive = true; void reload().catch(e => { if (alive) setError(userMessage(e)); }); return () => { alive = false; }; }, [kind]);
  async function save() {
    setBusy(true); setError('');
    try {
      const config = kind === 'networks' ? {} : { network, concurrency: Number(concurrency), platforms, daggerPort: Number(port), ...(native ? {...nativeFields,nativePort:Number(nativeFields.nativePort)} : {}) };
      const secrets = kind === 'networks' ? {address,client_key:JSON.parse(clientKey)} : native ? {ssh_key:sshKey,known_hosts:knownHosts} : {};
      await request(path(kind), { method: 'POST', body: JSON.stringify({ operationId: operation.current, name, configuration: config, secrets, projects: kind === 'builds' ? projects : [] }) });
      setAdding(false); setClientKey(''); setAddress(''); setSshKey(''); setKnownHosts('');
      await reload();
    } catch (e) { setError(userMessage(e)); } finally { setBusy(false); }
  }
  async function revoke(row: ProviderConnection) {
    setBusy(true); setError('');
    try { await request(`${path(kind)}/${row.id}/revoke`, { method: 'POST', body: JSON.stringify({revision: row.revision}) }); setRemoving(undefined); await reload(); }
    catch (e) { toast.error(userMessage(e)); } finally { setBusy(false); }
  }
  return <section className="grid gap-5" aria-label={kind === 'networks' ? 'Networks' : 'Build providers'} aria-busy={busy}>
    <PanelContentHeader title={kind === 'networks' ? 'Networks' : 'Build providers'} actions={<Button size="sm" disabled={busy} onClick={() => { if (!adding) operation.current = crypto.randomUUID(); if (adding) { setClientKey(''); setAddress(''); setSshKey(''); setKnownHosts(''); } setAdding(!adding); setError(''); }}> {adding ? 'Cancel' : kind === 'networks' ? 'Add network' : 'Add provider'}</Button>} />
    {error && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
    {adding && <form aria-describedby={error ? errorId : undefined} className={formClass} onSubmit={e => { e.preventDefault(); void save(); }}>
      <Field label="Name"><Input required value={name} maxLength={120} onChange={e => setName(e.target.value)} /></Field>
      {kind === 'networks' ? <>
        <p>Tailcat</p>
        <Field label="Address"><Input required type="password" value={address} autoComplete="off" onChange={e => setAddress(e.target.value)} /></Field>
        <Field label="Client key"><textarea required className="w-full rounded-md border p-2" rows={5} value={clientKey} autoComplete="off" spellCheck={false} onChange={e => setClientKey(e.target.value)} /></Field>
        <p className="text-sm text-muted-foreground">Paste the saved Tailcat client key file. Allow its public key on the build machine.</p>
      </> : <>
        <Choice label="Network" value={network} items={networks.map(n => ({id:n.id,name:n.name}))} onValueChange={setNetwork} />
        <Field label="Dagger port"><Input required type="number" min={1} max={65535} value={port} onChange={e => setPort(e.target.value)} /></Field>
        <CapacityFields concurrency={concurrency} setConcurrency={setConcurrency} platforms={platforms} setPlatforms={setPlatforms} native={native} />
        <fieldset className="grid gap-2"><legend>Projects</legend>{session?.projects.map(project => <label key={project.id} className="flex gap-2"><input type="checkbox" checked={projects.includes(project.id)} onChange={e => setProjects(e.target.checked ? [...projects,project.id] : projects.filter(id => id !== project.id))} />{project.name}</label>)}</fieldset>
        <label className="flex gap-2"><input type="checkbox" checked={native} onChange={e => { setNative(e.target.checked); setPlatforms(e.target.checked ? [...platforms.filter(p => p !== 'darwin/arm64'), 'darwin/arm64'] : platforms.filter(p => p !== 'darwin/arm64')); }} />Also compile macOS ARM64 artifacts over SSH</label>
        {native && <>
          {Object.entries({nativePort:'SSH port',sshUser:'Build account',sshHostAlias:'SSH host name',workRoot:'Build directory',workerPath:'Releases executable',workerSha256:'Releases SHA-256',adapter:'Native adapter',adapterSha256:'Adapter SHA-256',nativeCache:'Native cache directory'}).map(([key,label]) => <Field key={key} label={label}><Input required value={nativeFields[key] ?? ''} onChange={e => setNativeFields({...nativeFields,[key]:e.target.value})} /></Field>)}
          <Field label="SSH private key"><textarea required className="w-full rounded-md border p-2" rows={4} value={sshKey} autoComplete="off" spellCheck={false} onChange={e => setSshKey(e.target.value)} /></Field>
          <Field label="Known host"><textarea required className="w-full rounded-md border p-2" rows={3} value={knownHosts} spellCheck={false} onChange={e => setKnownHosts(e.target.value)} /></Field>
        </>}
      </>}
      <SettingsActions><Button type="submit" size="sm" disabled={busy}>{busy ? 'Saving…' : 'Save'}</Button></SettingsActions>
    </form>}
    <DividedList card>{rows.map(row => <DetailRow icon={null} key={row.id} title={row.name} meta={kind === 'networks' ? 'Tailcat' : 'Dagger'} actions={<>
      {kind === 'builds' && <Button size="sm" variant="secondary" disabled={busy} onClick={() => {setEditing(editing === row.id ? undefined : row.id); setRemoving(undefined);}}>Settings</Button>}
      <Button size="sm" variant="secondary" disabled={busy} onClick={() => {setRemoving(row.id); setEditing(undefined);}}>Disconnect</Button>
    </>} panel={removing === row.id ? <ConfirmInline label={`Disconnect ${row.name}`} message={`Disconnect ${row.name}?`} confirmLabel="Disconnect" busy={busy} onConfirm={() => void revoke(row)} onCancel={() => setRemoving(undefined)} /> : editing === row.id ? <ProviderCapacity key={row.revision} row={row} saved={async () => {setEditing(undefined); await reload();}} /> : undefined} />)}</DividedList>
    {loaded && !adding && !rows.length && !error && <p className="text-sm text-muted-foreground">No {kind === 'networks' ? 'networks' : 'build providers'} connected.</p>}
  </section>;
}

const targets = ['linux/amd64', 'linux/arm64', 'darwin/arm64'];
function CapacityFields({concurrency, setConcurrency, platforms, setPlatforms, native}: {
  concurrency:string; setConcurrency:(value:string) => void; platforms:string[]; setPlatforms:(values:string[]) => void; native:boolean;
}) {
  return <>
    <Field label="Concurrent jobs"><Input required type="number" min={1} max={32} value={concurrency} onChange={event => setConcurrency(event.target.value)} /></Field>
    <fieldset className="grid gap-2"><legend>Target platforms</legend>{targets.filter(target => native || target !== 'darwin/arm64').map(target => <label key={target} className="flex gap-2"><input type="checkbox" checked={platforms.includes(target)} onChange={event => setPlatforms(event.target.checked ? [...platforms,target] : platforms.filter(value => value !== target))} />{target}</label>)}</fieldset>
  </>;
}
function ProviderCapacity({row, saved}: {row:ProviderConnection;saved:() => Promise<void>}) {
  const native = !!row.configuration.nativePort;
  const configured = row.configuration.platforms;
  const [platforms, setPlatforms] = useState<string[]>(Array.isArray(configured) ? configured : native ? ['linux/amd64','darwin/arm64'] : ['linux/amd64']);
  const [concurrency, setConcurrency] = useState(String(row.configuration.concurrency ?? 1));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const errorId = useId();
  async function save() {
    setBusy(true); setError('');
    try { await request(`${path('builds')}/${row.id}`, {method:'PUT',body:JSON.stringify({revision:row.revision,concurrency:Number(concurrency),platforms})}); await saved(); }
    catch(error) {setError(userMessage(error));} finally {setBusy(false);}
  }
  return <form className={formClass} aria-describedby={error ? errorId : undefined} onSubmit={event => {event.preventDefault(); void save();}}>
    <CapacityFields concurrency={concurrency} setConcurrency={setConcurrency} platforms={platforms} setPlatforms={setPlatforms} native={native} />
    {error && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
    <SettingsActions><Button size="sm" type="submit" disabled={busy}>{busy ? 'Saving…' : 'Save'}</Button></SettingsActions>
  </form>;
}

type BuildSelection = {connectionId:string|null;connectionIds?:string[];connections:{id:string;name:string;state?:string}[]};
export function BuildConnection({ org, project }: { org: string; project: string }) {
  const endpoint = `/api/v1/organizations/${encodeURIComponent(org)}/projects/${encodeURIComponent(project)}/build-connection`;
  const [data, setData] = useState<BuildSelection | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  useEffect(() => { let alive = true; void request<BuildSelection>(endpoint).then(next => { if (alive) setData(next); }, e => { if (alive) setError(userMessage(e)); }); return () => { alive = false; }; }, [endpoint]);
  const selected = data?.connectionIds ?? (data?.connectionId ? [data.connectionId] : []);
  async function change(connectionIds:string[]) {
    setBusy(true); setError('');
    try { setData(await request(endpoint, {method:'PUT',body:JSON.stringify({connectionIds})})); }
    catch(e) {setError(userMessage(e));} finally {setBusy(false);}
  }
  function move(index:number, direction:number) {
    const next = [...selected];
    [next[index],next[index + direction]] = [next[index + direction],next[index]];
    void change(next);
  }
  return <div className="grid gap-3" aria-label="Build providers" aria-busy={busy}>
    <ol className="grid gap-2">{selected.map((id,index) => {
      const connection = data?.connections.find(connection => connection.id === id);
      return <li key={id} className="flex flex-wrap items-center gap-2"><span className="mr-auto">{connection?.name ?? 'Disconnected provider'}{connection?.state && connection.state !== 'active' ? ' (disconnected)' : ''}</span>
        <Button size="sm" variant="ghost" disabled={busy || index === 0} aria-label={`Move ${connection?.name ?? 'provider'} earlier`} onClick={() => move(index,-1)}>Up</Button>
        <Button size="sm" variant="ghost" disabled={busy || index === selected.length - 1} aria-label={`Move ${connection?.name ?? 'provider'} later`} onClick={() => move(index,1)}>Down</Button>
        <Button size="sm" variant="secondary" disabled={busy} aria-label={`Remove ${connection?.name ?? 'provider'}`} onClick={() => void change(selected.filter(value => value !== id))}>Remove</Button>
      </li>;
    })}</ol>
    <Choice label="Add build provider" empty={selected.length ? 'Choose provider' : 'Installation default'} disabled={busy || !data || selected.length >= 32} value="" onValueChange={id => {if(id) void change([...selected,id]);}} items={(data?.connections ?? []).filter(connection => !selected.includes(connection.id) && (!connection.state || connection.state === 'active'))} />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
  </div>;
}
