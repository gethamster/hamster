import { useEffect, useRef, useState } from 'react';
import { Copy } from 'lucide-react';
import { post, request } from './api';
import { useAuth } from './auth/AuthBoundary';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { ListToolbar } from './components/ListToolbar';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { SettingsStatus, SettingsActions } from './components/SettingsSection';
import { LoadingPulse } from './components/LoadingPulse';
import './telemetry.css';
import { Choice, Field, formClass, reloadWarning } from './admin/AdminControls';
import { isAccessRefusal, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';
import { runAction } from './run-action';
import { SignalsHandoff } from './SignalsHandoff';

type RecordRow = { id: string; name?: string; scope?: string; environment?: string; revoked_at?: string; last_received_at?: string };
type Data = { items: RecordRow[]; endpoint: string; grpc_endpoint: string };
/** `canManageAccess`: the member may add and revoke application credentials; any member of the project reads them. */
export function TelemetrySettings({ orgId, projectId, canManageAccess }: { orgId: string; projectId: string; canManageAccess: boolean }) {
  const { session } = useAuth();
  const configured = !!session.projects.find(project => project.orgId === orgId && project.id === projectId)?.telemetryConfigured;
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
  const [revoking, setRevoking] = useState<string | null>(null);
  const operation = useRef(crypto.randomUUID());
  const generation = useRef(0);
  // The endpoints the shown-once token was issued with, so a failed or refused reload cannot take the token off screen.
  const issued = useRef<Data | null>(null);
  const base = `/api/v1/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(projectId)}/telemetry`;
  const selection = `${base}?view=credentials`;
  const data = loaded?.selection === selection ? loaded : null;
  useEffect(() => {
    const abort = new AbortController();
    ++generation.current; setData(null); setToken(''); setError(''); setAdding(false); setBusy(false);
    if (configured) void refresh(abort.signal).catch(failure => { if (!abort.signal.aborted) setError(userMessage(failure)); });
    return () => { ++generation.current; abort.abort(); };
  }, [base, configured]);
  async function refresh(signal?: AbortSignal) {
    const current = generation.current;
    const result = await request<Data>(selection, { signal });
    if (current === generation.current && !signal?.aborted) setData({ ...result, selection });
  }
  // The reload after a successful change: its failure is not the change's failure.
  async function reload() {
    const current = generation.current;
    try { await refresh(); } catch (failure) {
      if (current !== generation.current) return;
      if (isAccessRefusal(failure)) { setData(null); setError(userMessage(failure)); }
      else reloadWarning('telemetry credentials', 'telemetry:reload', failure);
    }
  }
  async function act(work: () => Promise<void>, toastId?: string) {
    if (busy) return;
    const current = generation.current; setBusy(true); setError('');
    try { await runAction(work, { toastId, onFormError: message => { if (current === generation.current) setError(message); } }); }
    finally { if (current === generation.current) setBusy(false); }
  }
  const snippet = issued.current && token ? `OTEL_EXPORTER_OTLP_ENDPOINT=${protocol === 'grpc' ? issued.current.grpc_endpoint : issued.current.endpoint}\nOTEL_EXPORTER_OTLP_PROTOCOL=${protocol}\nOTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20${token}\nOTEL_SERVICE_NAME=${name || 'my-application'}` : '';
  const visible = data?.items.filter(item => (!filterEnvironment.length || filterEnvironment.includes(item.environment ?? ''))) ?? [];
  const environments = [...new Set([...filterEnvironment, ...(data?.items.map(item => item.environment).filter((value): value is string => Boolean(value)) ?? [])])];
  const noMatches = !!data?.items.length && visible.length === 0;
  const loading = configured && !data && !error;
  return <section className="telemetry-view" aria-label="Telemetry" aria-busy={busy || loading}>
    <PanelContentHeader title="Telemetry" />
    {configured && <ListToolbar filters={[
      { ariaLabel: 'Environment', singularLabel: 'Environment', pluralLabel: 'Environments', values: filterEnvironment, onChange: setFilterEnvironment,
        options: environments.map(value => ({ value, label: value })) },
    ]} />}
    <div className="telemetry-results">
    {error && <div className="telemetry-feedback" role="alert"><p className="text-sm text-destructive">{error}</p></div>}
    {loading && <div className="telemetry-feedback"><LoadingPulse label="Loading…" /></div>}
    {data && <>
      <div className={formClass}><Choice label="Protocol" items={[{id:"http/protobuf",name:"OTLP HTTP"},{id:"grpc",name:"OTLP gRPC"}]} value={protocol} onValueChange={setProtocol} /><Field label="OTLP endpoint"><Input value={protocol === "grpc" ? data.grpc_endpoint : data.endpoint} readOnly /></Field></div>
      {canManageAccess && !adding && !!data.items.length && <Button className="self-start" disabled={busy} onClick={() => { setAdding(true); operation.current = crypto.randomUUID(); setToken(''); }}>Add application</Button>}
      {adding && <form className={formClass} onSubmit={event => { event.preventDefault(); const current = generation.current; void act(async () => {
        const result = await post<{ token?: string }>(base, { operationId: operation.current, environment, name });
        if (current !== generation.current) return;
        issued.current = data; setToken(result.token ?? ''); setCopied(false); setAdding(false);
        if (!result.token) setError('This credential was already created. Create a new credential if you did not save its token.');
        await reload();
      }); }}>
        <Field label="Application name"><Input required maxLength={128} value={name} onChange={event => { setName(event.target.value); operation.current = crypto.randomUUID(); }} /></Field>
        <Field label="Environment"><Input required maxLength={128} pattern="[A-Za-z0-9][A-Za-z0-9._:-]*" value={environment} onChange={event => { setEnvironment(event.target.value); operation.current = crypto.randomUUID(); }} /></Field>
        <SettingsActions><Button type="submit" disabled={busy}>Create credential</Button><Button variant="ghost" type="button" disabled={busy} onClick={() => setAdding(false)}>Cancel</Button></SettingsActions>
      </form>}
    </>}
    {token && <div className="grid gap-2"><p className="text-sm">Save this configuration now. The token is shown once.</p><pre className="overflow-x-auto rounded-lg border p-3 text-xs">{snippet}</pre><div className="flex gap-2"><Button size="sm" variant="secondary" onClick={() => void navigator.clipboard.writeText(snippet).then(() => { setCopied(true); toast.dismiss('telemetry:copy'); }, () => toast.error('Studio can’t copy the configuration. Select it and copy it.', { id: 'telemetry:copy' }))}><Copy size={14} />{copied ? 'Copied' : 'Copy configuration'}</Button><Button size="sm" variant="ghost" onClick={() => setToken('')}>Dismiss token</Button></div></div>}
    {!configured ? <SettingsStatus label="Telemetry" description="Not configured" /> : data && !adding && !token && !data.items.length ? <SettingsStatus label="No application credentials" action={canManageAccess && <Button size="sm" variant="secondary" disabled={busy} onClick={() => { setAdding(true); operation.current = crypto.randomUUID(); }}>Add application</Button>} /> : noMatches && !adding && <SettingsStatus label="No matching application credentials" action={<Button size="sm" variant="secondary" onClick={() => setFilterEnvironment([])}>Clear filters</Button>} />}
    {visible.length > 0 && <DividedList card>{visible.map(item => <DetailRow key={item.id} icon={null} title={item.name} meta={`${item.environment} · ${item.revoked_at ? 'Revoked' : item.last_received_at ? `Last received ${new Date(item.last_received_at).toLocaleString()}` : 'Waiting for the first telemetry batch'}`}
      actions={canManageAccess && !item.revoked_at && <Button size="sm" variant="outline" disabled={busy || item.scope !== 'product'} aria-expanded={revoking === item.id} onClick={() => setRevoking(revoking === item.id ? null : item.id)}>Revoke</Button>}
      panel={!item.revoked_at && revoking === item.id && <ConfirmInline label={`Revoke ${item.name ?? 'credential'}`} message={`Revoke ${item.name ?? 'this credential'}? Its token stops working. You cannot undo this.`} confirmLabel="Revoke" busy={busy}
        onConfirm={() => void act(async () => {
          await post(`${base}/${item.id}/revoke`, { operationId: crypto.randomUUID() });
          setRevoking(null);
          await reload();
        }, 'telemetry:revoke')} onCancel={() => setRevoking(null)} />} />)}</DividedList>}
    {configured && <SignalsHandoff key={`${orgId}:${projectId}`} orgId={orgId} projectId={projectId} />}
    </div>
  </section>;
}
