import { useEffect, useRef, useState } from 'react';
import { Copy } from 'lucide-react';
import { post, request } from './api';
import { useAuth } from './auth/AuthBoundary';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PageHeader } from './components/PageHeader';
import { ListToolbar } from './components/ListToolbar';
import { useProjectSelection } from './components/useProjectSelection';
import { EmptyList } from './components/EmptyList';
import './telemetry.css';
import { Choice, Field } from './admin/AdminControls';

type RecordRow = { id?: string; name?: string; scope?: string; affected_id?: string; environment?: string; revoked_at?: string; last_received_at?: string; status?: string; service?: string; kind?: string; issue_id?: string; trace_id?: string; model?: string; provider?: string; outcome?: string; first_token_ms?: number | null; first_byte_ms?: number | null; admission_ms?: number | null; credentials_ms?: number | null; upstream_headers_ms?: number | null; downstream_wait_ms?: number | null; duration_ms?: number | null; max_chunk_gap_ms?: number | null; opened_at?: string; recovered_at?: string; summary?: string; closed_at?: string; closure_reason?: string };
type IssueDetail = { resolutions: { id: string; verified_at: string; release_id: string; commit_sha: string; summary: string }[]; finding: { source_ref: string; summary: string }; occurrences: { observed_at: string; failed: boolean; source_ref: string }[]; incidents: RecordRow[]; investigations: (RecordRow & { hypotheses?: string[]; limitations?: string[]; evidence?: string[] })[] };
type Data = { items: RecordRow[]; endpoint: string; grpc_endpoint: string };
export function TelemetrySettings({ orgId, signals = false, page = false }: { orgId: string; signals?: boolean; page?: boolean }) {
  const { session } = useAuth();
  const projects = session.projects.filter(project => project.orgId === orgId);
  const [project, setProject] = useProjectSelection(orgId, projects);
  const selectedProject = projects.find(item => item.id === project);
  const configured = !!selectedProject?.backendProjectId;
  const [view, setView] = useState(signals ? 'issues' : 'credentials');
  const [loaded, setData] = useState<(Data & { selection: string }) | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [name, setName] = useState('');
  const [environment, setEnvironment] = useState('development');
  const [token, setToken] = useState('');
  const [protocol, setProtocol] = useState('http/protobuf');
  const [filterEnvironment, setFilterEnvironment] = useState<string[]>([]);
  const [filterScope, setFilterScope] = useState<string[]>([]);
  const [detail, setDetail] = useState<IssueDetail | null>(null);
  const [selectedIssue, setSelectedIssue] = useState('');
  const [closing, setClosing] = useState('');
  const [reason, setReason] = useState('');
  const [copied, setCopied] = useState(false);
  const [adding, setAdding] = useState(false);
  const operation = useRef(crypto.randomUUID());
  const generation = useRef(0);
  const base = `/api/v1/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(project)}/telemetry`;
  const selection = `${base}?view=${view}`;
  const data = loaded?.selection === selection ? loaded : null;
  useEffect(() => {
    const abort = new AbortController();
    ++generation.current; setDetail(null); setSelectedIssue(''); setData(null); setToken(''); setError(''); setAdding(false); setBusy(false);
    if (project && configured) void refresh(abort.signal).catch(failure => { if (!abort.signal.aborted) setError(failure.message); });
    return () => { ++generation.current; abort.abort(); };
  }, [base, view, configured]);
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
  const visible = data?.items.filter(item => (!filterEnvironment.length || filterEnvironment.includes(item.environment ?? '')) && (!filterScope.length || filterScope.includes(item.scope ?? ''))) ?? [];
  const environments = [...new Set([...filterEnvironment, ...(data?.items.map(item => item.environment).filter((value): value is string => Boolean(value)) ?? [])])];
  async function openIssue(id: string) {
    setSelectedIssue(id); setDetail(null);
    const current = generation.current;
    await act(async () => { const result = await request<IssueDetail>(`${base}/issues/${id}`); if (current === generation.current) setDetail(result); });
  }
  const milliseconds = (value: number | null | undefined) => value == null ? 'Not observed' : `${(value / 1000).toFixed(2)} s`;
  const emptyMessage = !project ? 'Select a project to view telemetry.' : !configured ? 'Telemetry isn’t configured for this project.' : data && visible.length === 0 ? (signals ? `No ${view} in this project yet.` : 'No application credentials yet.') : '';
  const loading = !!project && configured && !data && !error;
  return <section className="telemetry-view" aria-label={signals ? 'Signals' : 'Telemetry'} aria-busy={busy || loading}>
    {page ? <PageHeader title="Signals" /> : <PanelContentHeader title={signals ? 'Signals' : 'Telemetry'} />}
    {!signals && projects.length > 0 && <Choice label="Project" items={projects} value={project} onValueChange={setProject} />}
    <ListToolbar filters={[
      ...(signals ? [{ ariaLabel: 'Signals view', singularLabel: 'View', pluralLabel: 'Views', multiple: false, values: [view], onChange: (values: string[]) => { if (values[0]) setView(values[0]); }, options: [
        { value: 'issues', label: 'Issues' }, { value: 'incidents', label: 'Incidents' }, { value: 'inference', label: 'Inference' },
      ] }] : []),
      { ariaLabel: 'Environment', singularLabel: 'Environment', pluralLabel: 'Environments', values: filterEnvironment, onChange: setFilterEnvironment,
        options: environments.map(value => ({ value, label: value })) },
      ...(signals ? [{ ariaLabel: 'Telemetry source', singularLabel: 'Source', pluralLabel: 'Sources', values: filterScope, onChange: setFilterScope, options: [
        { value: 'system', label: 'System' }, { value: 'delivery', label: 'Delivery' }, { value: 'product', label: 'Product' },
      ] }] : []),
    ]} />
    <div className="telemetry-results">
    {error && <div className="telemetry-feedback" role="alert"><p className="text-sm text-destructive">{error}</p></div>}
    {loading && <div className="telemetry-feedback" role="status"><p className="text-sm text-muted-foreground">Loading…</p></div>}
    {!signals && data && <>
      <Choice label="Protocol" items={[{id:"http/protobuf",name:"OTLP HTTP"},{id:"grpc",name:"OTLP gRPC"}]} value={protocol} onValueChange={setProtocol} /><Field label="OTLP endpoint"><Input value={protocol === "grpc" ? data.grpc_endpoint : data.endpoint} readOnly /></Field>
      {!adding && <Button className="justify-self-start" disabled={busy} onClick={() => { setAdding(true); operation.current = crypto.randomUUID(); setToken(''); }}>Add application</Button>}
      {adding && <form className="grid gap-3" onSubmit={event => { event.preventDefault(); const current = generation.current; void act(async () => {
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
    {visible.length > 0 && <div className="divide-y divide-border">{visible.map((item, index) => <article key={item.id ?? item.trace_id ?? index} className="grid gap-2 py-3 text-sm">
      <div className="flex items-start justify-between gap-3"><div><p className="font-medium">{item.name ?? item.service ?? item.model ?? item.kind}</p><p className="text-muted-foreground">{[item.environment, item.affected_id, item.kind, item.status ?? item.outcome].filter(Boolean).join(' · ')}</p></div>
        {!signals && !item.revoked_at && <Button size="sm" variant="ghost" disabled={busy || item.scope !== 'product'} onClick={() => void act(async () => { await post(`${base}/${item.id}/revoke`, { operationId: crypto.randomUUID() }); await refresh(); })}>Revoke</Button>}
      </div>
      {!signals && <p>{item.revoked_at ? 'Revoked' : item.last_received_at ? `Last received ${new Date(item.last_received_at).toLocaleString()}` : 'Waiting for the first telemetry batch'}</p>}
      {view === 'inference' && <dl className="grid grid-cols-2 gap-1"><dt>Admission</dt><dd>{milliseconds(item.admission_ms)}</dd><dt>Credentials</dt><dd>{milliseconds(item.credentials_ms)}</dd><dt>Upstream headers</dt><dd>{milliseconds(item.upstream_headers_ms)}</dd><dt>First byte</dt><dd>{milliseconds(item.first_byte_ms)}</dd><dt>First token</dt><dd>{milliseconds(item.first_token_ms)}</dd><dt>Total duration</dt><dd>{milliseconds(item.duration_ms)}</dd><dt>Longest stream gap</dt><dd>{milliseconds(item.max_chunk_gap_ms)}</dd><dt>Downstream wait</dt><dd>{milliseconds(item.downstream_wait_ms)}</dd><dt>Trace</dt><dd className="break-all font-mono text-xs">{item.trace_id}</dd></dl>}
      {signals && (view === 'issues' || view === 'incidents') && <Button className="justify-self-start" size="sm" variant="ghost" disabled={busy} onClick={() => void openIssue(item.issue_id ?? item.id!)}>View issue history</Button>}
      {item.opened_at && <p>Opened {new Date(item.opened_at).toLocaleString()}{item.recovered_at ? ` · Recovered ${new Date(item.recovered_at).toLocaleString()}` : ''}</p>}
      {item.summary && <p>{item.summary}</p>}
      {item.closed_at && <p>Operator closed {new Date(item.closed_at).toLocaleString()}: {item.closure_reason}</p>}
      {view==='incidents' && item.status==='open' && closing!==item.id && <Button className="justify-self-start" size="sm" variant="ghost" onClick={() => {setClosing(item.id!);setReason('');}}>Close incident</Button>}
      {closing===item.id && <form className="grid gap-2" onSubmit={event=>{event.preventDefault();void act(async()=>{await post(`${base}/incidents/${item.id}/close`,{operationId:crypto.randomUUID(),reason});setClosing('');await refresh();});}}><Field label="Closure reason"><Input required maxLength={2048} value={reason} onChange={event=>setReason(event.target.value)} /></Field><p className="text-xs text-muted-foreground">Closing records your decision. It does not claim the service recovered.</p><div className="flex gap-2"><Button size="sm" disabled={busy} type="submit">Record closure</Button><Button size="sm" variant="ghost" type="button" onClick={()=>setClosing('')}>Cancel</Button></div></form>}
    </article>)}</div>}
    {selectedIssue && <section aria-label="Issue history" className="grid gap-4 rounded-lg border p-4">
      <div className="flex justify-between"><h2 className="font-medium">Issue history</h2><Button variant="ghost" size="sm" onClick={() => { setSelectedIssue(''); setDetail(null); }}>Close history</Button></div>
      {!detail ? <p role="status">Loading history…</p> : <>
        <p>{detail.finding.summary}</p><p className="break-all font-mono text-xs">{detail.finding.source_ref}</p>
        <h3 className="font-medium">Incidents</h3>{detail.incidents.map(incident => <p key={incident.id}>{new Date(incident.opened_at!).toLocaleString()} · {incident.status}{incident.recovered_at ? ` · Recovered ${new Date(incident.recovered_at).toLocaleString()}` : ''}</p>)}
        <h3 className="font-medium">Investigations</h3>{detail.investigations.length === 0 && <p>No investigations yet.</p>}{detail.investigations.map(investigation => <div className="grid gap-1" key={investigation.id}><p>{investigation.status} · {investigation.summary ?? 'Awaiting diagnosis'}</p>{investigation.hypotheses?.map((value,index) => <p key={index}>Hypothesis: {value}</p>)}{investigation.limitations?.map((value,index) => <p key={index}>Coverage limit: {value}</p>)}{investigation.evidence?.map(value => <p key={value} className="break-all text-xs">Evidence: {value}</p>)}</div>)}
        <h3 className="font-medium">Release-verified fixes</h3>{detail.resolutions.length===0 ? <p>No release-verified fix has been recorded.</p> : detail.resolutions.map(receipt=><div key={receipt.id}><p>{receipt.summary}</p><p className="text-xs">Verified {new Date(receipt.verified_at).toLocaleString()} · {receipt.release_id} · {receipt.commit_sha}</p></div>)}
        <h3 className="font-medium">Observations</h3><ol className="grid gap-2">{detail.occurrences.map((occurrence,index) => <li key={index}><p>{new Date(occurrence.observed_at).toLocaleString()} · {occurrence.failed ? 'Failure' : 'Successful observation'}</p><p className="break-all font-mono text-xs">{occurrence.source_ref}</p></li>)}</ol>
        <p className="text-xs text-muted-foreground">Recovery describes successful observations. Release-verified fixes remain a separate finding record.</p>
      </>}
    </section>}
    </div>
  </section>;
}
