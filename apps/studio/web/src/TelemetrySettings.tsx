import { useEffect, useRef, useState } from 'react';
import { Copy } from 'lucide-react';
import { post, request } from './api';
import { useAuth } from './auth/AuthBoundary';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { ListToolbar } from './components/ListToolbar';
import { useProjectSelection } from './components/useProjectSelection';
import { EmptyList } from './components/EmptyList';
import './telemetry.css';
import { Choice, Field, formClass } from './admin/AdminControls';

type RecordRow = { id: string; name?: string; scope?: string; environment?: string; revoked_at?: string; last_received_at?: string };
type Data = { items: RecordRow[]; endpoint: string; grpc_endpoint: string };
export function TelemetrySettings({ orgId }: { orgId: string }) {
  const { session } = useAuth();
  const projects = session.projects.filter(project => project.orgId === orgId);
  const [project, setProject] = useProjectSelection(orgId, projects);
  const selectedProject = projects.find(item => item.id === project);
  const configured = !!selectedProject?.backendProjectId;
  const [loaded, setData] = useState<(Data & { selection: string }) | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [name, setName] = useState('');
  const [environment, setEnvironment] = useState('development');
  const [token, setToken] = useState('');
  const [protocol, setProtocol] = useState('http/protobuf');
  const [filterEnvironment, setFilterEnvironment] = useState<string[]>([]);
  const [copied, setCopied] = useState(false);
  const [adding, setAdding] = useState(false);
  const operation = useRef(crypto.randomUUID());
  const generation = useRef(0);
  const base = `/api/v1/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(project)}/telemetry`;
  const selection = `${base}?view=credentials`;
  const data = loaded?.selection === selection ? loaded : null;
  useEffect(() => {
    const abort = new AbortController();
    ++generation.current; setData(null); setToken(''); setError(''); setAdding(false); setBusy(false);
    if (project && configured) void refresh(abort.signal).catch(failure => { if (!abort.signal.aborted) setError(failure.message); });
    return () => { ++generation.current; abort.abort(); };
  }, [base, configured]);
  async function refresh(signal?: AbortSignal) {
    const current = generation.current;
    const result = await request<Data>(selection, { signal });
    if (current === generation.current && !signal?.aborted) setData({ ...result, selection });
  }
  async function act(work: () => Promise<void>) {
    if (busy) return;
    const current = generation.current; setBusy(true); setError('');
    try { await work(); } catch (failure) { if (current === generation.current) setError((failure as Error).message); }
    finally { if (current === generation.current) setBusy(false); }
  }
  const snippet = data && token ? `OTEL_EXPORTER_OTLP_ENDPOINT=${protocol === 'grpc' ? data.grpc_endpoint : data.endpoint}\nOTEL_EXPORTER_OTLP_PROTOCOL=${protocol}\nOTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20${token}\nOTEL_SERVICE_NAME=${name || 'my-application'}` : '';
  const visible = data?.items.filter(item => (!filterEnvironment.length || filterEnvironment.includes(item.environment ?? ''))) ?? [];
  const environments = [...new Set([...filterEnvironment, ...(data?.items.map(item => item.environment).filter((value): value is string => Boolean(value)) ?? [])])];
  const emptyMessage = !project ? 'Select a project to view telemetry.' : !configured ? 'Telemetry isn’t configured for this project.' : data && visible.length === 0 ? 'No application credentials yet.' : '';
  const loading = !!project && configured && !data && !error;
  return <section className="telemetry-view" aria-label="Telemetry" aria-busy={busy || loading}>
    <PanelContentHeader title="Telemetry" />
    {projects.length > 0 && <Choice label="Project" items={projects} value={project} onValueChange={setProject} />}
    <ListToolbar filters={[
      { ariaLabel: 'Environment', singularLabel: 'Environment', pluralLabel: 'Environments', values: filterEnvironment, onChange: setFilterEnvironment,
        options: environments.map(value => ({ value, label: value })) },
    ]} />
    <div className="telemetry-results">
    {error && <div className="telemetry-feedback" role="alert"><p className="text-sm text-destructive">{error}</p></div>}
    {loading && <div className="telemetry-feedback" role="status"><p className="text-sm text-muted-foreground">Loading…</p></div>}
    {data && <>
      <div className={formClass}><Choice label="Protocol" items={[{id:"http/protobuf",name:"OTLP HTTP"},{id:"grpc",name:"OTLP gRPC"}]} value={protocol} onValueChange={setProtocol} /><Field label="OTLP endpoint"><Input value={protocol === "grpc" ? data.grpc_endpoint : data.endpoint} readOnly /></Field></div>
      {!adding && <Button className="self-start" disabled={busy} onClick={() => { setAdding(true); operation.current = crypto.randomUUID(); setToken(''); }}>Add application</Button>}
      {adding && <form className={formClass} onSubmit={event => { event.preventDefault(); const current = generation.current; void act(async () => {
        const result = await post<{ token?: string }>(base, { operationId: operation.current, environment, name });
        if (current !== generation.current) return;
        setToken(result.token ?? ''); setCopied(false); setAdding(false); await refresh();
        if (!result.token) setError('This credential was already created. Create a new credential if you did not save its token.');
      }); }}>
        <Field label="Application name"><Input required maxLength={128} value={name} onChange={event => { setName(event.target.value); operation.current = crypto.randomUUID(); }} /></Field>
        <Field label="Environment"><Input required maxLength={128} pattern="[A-Za-z0-9][A-Za-z0-9._:-]*" value={environment} onChange={event => { setEnvironment(event.target.value); operation.current = crypto.randomUUID(); }} /></Field>
        <div className="flex gap-2"><Button type="submit" disabled={busy}>Create credential</Button><Button variant="ghost" type="button" disabled={busy} onClick={() => setAdding(false)}>Cancel</Button></div>
      </form>}
      {token && <div className="grid gap-2"><p className="text-sm">Save this configuration now. The token is shown once.</p><pre className="overflow-x-auto rounded-lg border p-3 text-xs">{snippet}</pre><div className="flex gap-2"><Button size="sm" variant="secondary" onClick={() => void act(async () => { await navigator.clipboard.writeText(snippet); setCopied(true); })}><Copy size={14} />{copied ? 'Copied' : 'Copy configuration'}</Button><Button size="sm" variant="ghost" onClick={() => setToken('')}>Dismiss token</Button></div></div>}
    </>}
    {emptyMessage && <EmptyList message={emptyMessage} />}
    {visible.length > 0 && <div className="divide-y divide-border">{visible.map(item => <article key={item.id} className="flex items-center justify-between gap-3 py-3 text-sm">
      <div><p className="font-medium">{item.name}</p><p className="text-muted-foreground">{item.environment}</p><p className="text-muted-foreground">{item.revoked_at ? 'Revoked' : item.last_received_at ? `Last received ${new Date(item.last_received_at).toLocaleString()}` : 'Waiting for the first telemetry batch'}</p></div>
      {!item.revoked_at && <Button size="sm" variant="outline" disabled={busy || item.scope !== 'product'} onClick={() => void act(async () => { await post(`${base}/${item.id}/revoke`, { operationId: crypto.randomUUID() }); await refresh(); })}>Revoke</Button>}
    </article>)}</div>}
    </div>
  </section>;
}
