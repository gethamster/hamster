import { useEffect, useId, useRef, useState } from 'react';
import { flushSync } from 'react-dom';
import { post, request } from './api';
import { useAuth } from './auth/AuthBoundary';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { FilterPill } from './components/FilterPill';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { SettingsStatus, SettingsActions, SettingsNote, SettingsRow } from './components/SettingsSection';
import { SetupGuideLink } from './components/SetupGuideLink';
import { LoadingPulse } from './components/LoadingPulse';
import { PanelAddAction } from './components/PanelAddAction';
import { CopyValue } from './components/CopyValue';
import { EvidenceDisclosure } from './components/EvidenceDisclosure';
import { StatusPill } from './components/StatusPill';
import { StatusRegion } from './components/StatusRegion';
import { Choice, Field, formClass, reloadWarning } from './admin/AdminControls';
import { isAccessRefusal, userMessage } from "./api-errors.mjs";
import { runAction } from './run-action';
import { signalName } from './alert-settings';
import { clearSettingsApplication, settingsApplicationFor } from './settings-route';
import { GitHubIntake } from './GitHubIntake';
import { SignalsHandoff } from './SignalsHandoff';
import { TelemetryKeys } from './TelemetryKeys';
import { IncidentDestinationsForm, useIncidentDestinations } from './IncidentDestinations';
import { incidentAlertSummary, isProductionEnvironment } from './incident-destinations.mjs';
import { dateAndSeconds } from './reader-dates.mjs';

export { isProductionEnvironment };

type RecordRow = { id: string; name?: string; scope?: string; environment?: string; revoked_at?: string; last_received_at?: string };
/** Each live application as the server judges it (`telemetry/sending.rs`), over all its tokens. */
type Application = { name: string; environment: string; state: string; lastReceivedAt?: string | null };
/** `addRefusal`: why an application added here could not work. */
type Data = { items: RecordRow[]; applications?: Application[]; endpoint: string; grpc_endpoint: string; envLines?: string[]; addRefusal?: string | null };
const fallbackEnvLines = (endpoint: string) => [
  `OTEL_EXPORTER_OTLP_ENDPOINT=${endpoint}`,
  'OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf',
  'OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20<your token>',
  'OTEL_SERVICE_NAME=<your app>',
];
function guideLinesForProtocol(lines: string[], protocol: string, endpoint: string, grpc: string) {
  return lines.map(line => {
    let value = line;
    if (protocol === 'grpc') {
      if (value.startsWith('OTEL_EXPORTER_OTLP_ENDPOINT=')) value = `OTEL_EXPORTER_OTLP_ENDPOINT=${grpc}`;
      if (value.startsWith('OTEL_EXPORTER_OTLP_PROTOCOL=')) value = 'OTEL_EXPORTER_OTLP_PROTOCOL=grpc';
    } else if (value.startsWith('OTEL_EXPORTER_OTLP_ENDPOINT=')) {
      value = `OTEL_EXPORTER_OTLP_ENDPOINT=${endpoint}`;
    }
    return value;
  });
}
function configurationFromGuide(lines: string[], token: string, protocol: string, endpoint: string, grpc: string, service: string) {
  return guideLinesForProtocol(lines, protocol, endpoint, grpc)
    .map(line => line.replaceAll('<your token>', () => token).replaceAll('<your app>', () => service))
    .join('\n');
}
/** `canManageAccess`: the member may add and revoke application credentials; any member of the project reads them. */
export function TelemetrySettings({ orgId, projectId, canManageAccess }: { orgId: string; projectId: string; canManageAccess: boolean }) {
  const { session } = useAuth();
  const configured = !!session.projects.find(project => project.orgId === orgId && project.id === projectId)?.telemetryConfigured;
  // Where this person can add an application when this project cannot take one.
  const elsewhere = session.projects.find(project => project.orgId === orgId && project.id !== projectId && !project.archived && project.telemetryConfigured && project.canManageAccess);
  const [loaded, setData] = useState<(Data & { selection: string; confirmed: RecordRow[] }) | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [name, setName] = useState('');
  const [environment, setEnvironment] = useState('development');
  const [token, setToken] = useState('');
  const [protocol, setProtocol] = useState('http/protobuf');
  const [filterEnvironment, setFilterEnvironment] = useState<string[]>([]);
  const [formError, setFormError] = useState('');
  const [uncertain, setUncertain] = useState('');
  const [refused, setRefused] = useState(false);
  const errorId = useId();
  const [adding, setAdding] = useState(false);
  // One panel is open at a time, so Edit alerts and Revoke never show together.
  const [panel, setPanel] = useState<{ id: string; task: 'alerts' | 'revoke' } | null>(null);
  // The open panel stays while the alerts form waits for an answer, so a failed save still has a place to show.
  const [alertsBusy, setAlertsBusy] = useState(false);
  const alertsTrigger = useRef<HTMLButtonElement>(null);
  const [revokedNotice, setRevokedNotice] = useState('');
  const section = useRef<HTMLElement>(null);
  const operation = useRef(crypto.randomUUID());
  const generation = useRef(0);
  // The endpoints the shown-once token was issued with, so a failed or refused reload cannot take the token off screen.
  const issued = useRef<Data | null>(null);
  const base = `/api/v1/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(projectId)}/telemetry`;
  const selection = `${base}?view=credentials`;
  const data = loaded?.selection === selection ? loaded : null;
  useEffect(() => {
    const abort = new AbortController();
    ++generation.current; setData(null); setToken(''); setError(''); setAdding(false); setBusy(false); setFormError(''); setUncertain(''); setRefused(false); setRevokedNotice('');
    // A link that names a new application opens the form with it.
    const asked = canManageAccess ? settingsApplicationFor(projectId) : null;
    if (asked) { setAdding(true); setName(asked.name); if (asked.environment) setEnvironment(asked.environment); }
    if (configured) void refresh(abort.signal).catch(failure => { if (!abort.signal.aborted) { setError(userMessage(failure)); setRefused(isAccessRefusal(failure)); } });
    return () => { ++generation.current; abort.abort(); };
  }, [base, configured]);
  async function refresh(signal?: AbortSignal) {
    const current = generation.current;
    const result = await request<Data>(selection, { signal });
    if (current !== generation.current || signal?.aborted) return;
    setData(previous => {
      const confirmed = previous?.selection === selection
        ? previous.confirmed.filter(row => !result.items.some(item => item.id === row.id))
        : [];
      return { ...result, selection, confirmed };
    });
  }
  // The reload after a successful change: its failure is not the change's failure.
  async function reload() {
    const current = generation.current;
    try { await refresh(); } catch (failure) {
      if (current !== generation.current) return;
      if (isAccessRefusal(failure)) { setData(null); setError(userMessage(failure)); setRefused(true); }
      else reloadWarning('telemetry credentials', 'telemetry:reload', failure);
    }
  }
  async function act(work: () => Promise<void>, toastId?: string) {
    if (busy) return;
    const current = generation.current; setBusy(true); setFormError(''); setUncertain('');
    try { await runAction(work, { toastId, onFormError: message => { if (current === generation.current) setFormError(message); }, onUncertain: message => { if (current === generation.current) setUncertain(message); } }); }
    finally { if (current === generation.current) setBusy(false); }
  }
  /** Creates an application and shows its token once. False when the page moved to another project meanwhile. */
  async function create(operationId: string, name: string, environment: string) {
    const current = generation.current;
    const result = await post<{ id: string; token?: string }>(base, { operationId, environment, name });
    if (current !== generation.current) return false;
    const row = { id: result.id, name, environment, scope: 'product' };
    setData(previous => {
      // A repeated create answers without a token, and the application may be revoked by now: the reload shows it as it is.
      if (!previous || previous.selection !== selection || !row.id || !result.token) return previous;
      if (previous.items.some(item => item.id === row.id) || previous.confirmed.some(item => item.id === row.id)) return previous;
      return { ...previous, confirmed: [...previous.confirmed, row] };
    });
    issued.current = data; setToken(result.token ?? ''); clearSettingsApplication(); setAdding(false);
    setFilterEnvironment([]);
    if (!result.token) setError('This credential was already created. Create a new credential if you did not save its token.');
    return true;
  }
  /** A new token for the same application, then the end of the old one, so a failure never leaves it without a token. */
  async function replace(old: { credentialId: string; name: string; environment: string }) {
    let done = false;
    await act(async () => {
      if (!await create(crypto.randomUUID(), old.name, old.environment)) return;
      setName(old.name); setEnvironment(old.environment); // The configuration names the application.
      try { await post(`${base}/${encodeURIComponent(old.credentialId)}/revoke`, { operationId: crypto.randomUUID() }); done = true; }
      finally { await reload(); }
      // The focused button leaves with its token. Focus the person moved elsewhere stays there.
      const focused = document.activeElement;
      if (focused === document.body || focused?.closest('[aria-label="Tokens to store"]')) section.current?.focus({ preventScroll: true });
    }, 'telemetry:replace');
    return done;
  }
  const envSource = data ?? issued.current;
  const envLines = envSource ? guideLinesForProtocol(envSource.envLines ?? fallbackEnvLines(envSource.endpoint), protocol, envSource.endpoint, envSource.grpc_endpoint) : [];
  const snippet = issued.current && token ? configurationFromGuide(issued.current.envLines ?? fallbackEnvLines(issued.current.endpoint), token, protocol, issued.current.endpoint, issued.current.grpc_endpoint, name || 'my-application') : '';
  const items = data ? [...data.items, ...data.confirmed] : [];
  const setupEndpoints = data ?? (token ? issued.current : null);
  const active = items.filter(item => !item.revoked_at);
  const setupState = token ? 'configuration' : adding ? 'adding' : active.length ? 'listed' : 'first';
  const shown = items.filter(item => !filterEnvironment.length || filterEnvironment.includes(item.environment ?? ''));
  const visible = shown.filter(item => !item.revoked_at);
  const revoked = shown.filter(item => item.revoked_at);
  const environments = [...new Set([...filterEnvironment, ...items.map(item => item.environment).filter((value): value is string => Boolean(value))])];
  const noMatches = active.length > 0 && visible.length === 0;
  const loading = configured && !data && !error;
  // Incidents from the platform's own records notify nobody, so only applications people add carry alert settings.
  const notifies = (item: RecordRow) => item.scope === 'product' && isProductionEnvironment(item.environment);
  const hasProduction = active.some(notifies);
  const incidents = useIncidentDestinations(base, configured && hasProduction);
  const alerts = incidents.state;
  function received(item: RecordRow) {
    if (item.last_received_at) return `Last received ${dateAndSeconds(item.last_received_at)}`;
    const application = item.scope === 'product' && data?.applications?.find(app => app.name === item.name?.trim() && app.environment === item.environment);
    if (!application || application.state !== 'stopped' || !application.lastReceivedAt) return 'Waiting for the first telemetry batch';
    return `Last received ${dateAndSeconds(application.lastReceivedAt)} with another token. Check that your app uses this one.`;
  }
  const isOpen = (item: RecordRow, task: 'alerts' | 'revoke') => panel?.id === item.id && panel.task === task;
  const toggle = (item: RecordRow, task: 'alerts' | 'revoke') => { setRevokedNotice(''); setPanel(isOpen(item, task) ? null : { id: item.id, task }); };
  function closeAlerts() {
    const trigger = alertsTrigger.current;
    if (!trigger) return; // The row left while the save ran.
    flushSync(() => { setAlertsBusy(false); setPanel(null); }); // A disabled button takes no focus.
    trigger.focus();
  }
  return <section ref={section} tabIndex={-1} className="grid min-w-0 gap-5 outline-none" aria-label="Telemetry" aria-busy={loading}>
    <PanelContentHeader title="Telemetry" titleAccessory={items.length > 0 && <FilterPill
      ariaLabel="Environment" singularLabel="Environment" pluralLabel="Environments" values={filterEnvironment} disabled={alertsBusy} onChange={setFilterEnvironment}
      options={environments.map(value => ({ value, label: value }))} />} actions={canManageAccess && data && !data.addRefusal && !token && <PanelAddAction label="Add application" open={adding} disabled={busy} onToggle={() => { clearSettingsApplication(); setAdding(!adding); setFormError(''); setUncertain(''); if (!adding) operation.current = crypto.randomUUID(); }} />} />
    <div className="grid min-w-0 gap-5">
    {error && <div className="grid gap-2"><p role="alert" className="text-sm text-destructive">{error}</p>{!data && !refused && <Button size="sm" variant="secondary" className="justify-self-start" onClick={() => { setError(''); void refresh().catch(failure => { setError(userMessage(failure)); setRefused(isAccessRefusal(failure)); }); }}>Try again</Button>}</div>}
    {canManageAccess && data?.addRefusal && <SettingsNote>{data.addRefusal}{elsewhere && <> <a className="underline underline-offset-4" href={`#settings/projects/${encodeURIComponent(elsewhere.id)}/telemetry`}>Open Telemetry in {elsewhere.name}</a></>}</SettingsNote>}
    {uncertain && <p role="alert" className="text-sm text-destructive">{uncertain}</p>}
    {loading && <LoadingPulse label="Loading telemetry credentials…" />}
    <StatusRegion className="sr-only">{revokedNotice}</StatusRegion>
    {configured && canManageAccess && <TelemetryKeys base={base} replaceDisabled={busy || !data || !!token} onReplace={replace} />}
    {setupEndpoints &&
      <EvidenceDisclosure key={`${selection}:${data ? setupState : 'issued'}`} label="Endpoint and protocol" defaultOpen={setupState !== 'listed'}>
        <div className={formClass}>
          <Choice label="Protocol" items={[{id:"http/protobuf",name:"OTLP HTTP"},{id:"grpc",name:"OTLP gRPC"}]} value={protocol} onValueChange={setProtocol} />
          <SettingsRow label="OTLP endpoint" control={<CopyValue value={protocol === "grpc" ? setupEndpoints.grpc_endpoint : setupEndpoints.endpoint} label="OTLP endpoint" toastId="telemetry:copy-endpoint" />} />
          {envLines.length > 0 && <pre className="overflow-x-auto rounded-lg border p-3 text-xs">{envLines.join('\n')}</pre>}
        </div>
      </EvidenceDisclosure>}
    {data && !data.addRefusal && adding && <form className={formClass} aria-describedby={formError ? errorId : undefined} onSubmit={event => { event.preventDefault(); void act(async () => { if (await create(operation.current, name, environment)) await reload(); }); }}>
        <Field label="Application name"><Input required autoFocus disabled={busy} {...signalName} value={name} onChange={event => { setName(event.target.value); operation.current = crypto.randomUUID(); }} /></Field>
        <Field label="Environment"><Input required disabled={busy} {...signalName} value={environment} onChange={event => { setEnvironment(event.target.value); operation.current = crypto.randomUUID(); }} /><p className="text-xs text-muted-foreground">Use <code>production</code> for live apps. Their incidents notify people.</p></Field>
        {formError && <p id={errorId} role="alert" className="text-sm text-destructive">{formError}</p>}
        <SettingsActions busy={busy} submitLabel="Create credential" busyLabel="Creating…" onCancel={() => { clearSettingsApplication(); setAdding(false); setFormError(''); setUncertain(''); }} />
    </form>}
    {token && <div className="grid min-w-0 gap-2">
      <p className="text-sm">Copy this configuration into your app’s environment. The token is shown once.
        {visible.length > 0 && ' After your app sends telemetry, reload this page to see “Last received”.'}
      </p>
      <pre className="overflow-x-auto rounded-lg border p-3 text-xs">{snippet}</pre>
      <div className="flex flex-wrap gap-2">
        <CopyValue value={snippet} displayValue="Copy configuration" label="Configuration" toastId="telemetry:copy" />
        <Button size="sm" variant="ghost" onClick={() => setToken('')}>Dismiss token</Button>
      </div>
    </div>}
    {!configured ? <SettingsStatus label="Telemetry" description={<>Signals finds problems in application telemetry. Connect a repository under Project → Source, or ask an installation administrator to connect Signals. Then add an application to send telemetry. <SetupGuideLink section="signals-telemetry">How to set up Signals</SetupGuideLink></>} /> : data && !adding && !token && !active.length ? items.length ? <SettingsStatus label="No active applications" description={`Every application here is revoked, so its token no longer works.${data.addRefusal ? '' : ' Add an application to send telemetry.'}`} /> : <SettingsStatus label="Nothing has sent telemetry yet" description={<>Signals finds application errors from telemetry.{!data.addRefusal && ' Add an application and send telemetry; “Last received” confirms it arrived.'} Controller events and log or metric rules need an operator to configure them.</>} /> : noMatches && !adding && <SettingsStatus label="No matching active applications" action={<Button size="sm" variant="secondary" onClick={() => setFilterEnvironment([])}>Clear filters</Button>} />}
    {!alerts && incidents.error && <p role="alert" className="text-sm text-destructive">{incidents.error}</p>}
    {visible.length > 0 && <DividedList card>{visible.map(item => <DetailRow key={item.id} icon={null} title={item.name} meta={<>{`${item.environment} · ${received(item)}`}{notifies(item) && alerts && <>
        <span className="block text-muted-foreground">Incident alerts: {incidentAlertSummary(alerts)}</span>
        {alerts.slackConnected && alerts.channelStopped && alerts.channel && <span className="block text-destructive">Hamster is no longer in #{alerts.channel.name}. Add it back or choose another channel.</span>}
      </>}</>}
      actions={item.scope !== 'product' ? <StatusPill>Used by the platform</StatusPill> : (canManageAccess || alerts?.canManage) && <>
        {notifies(item) && alerts?.canManage && <Button ref={isOpen(item, 'alerts') ? alertsTrigger : undefined} size="sm" variant="secondary" disabled={alertsBusy} aria-label={`Edit alerts for ${item.name ?? 'credential'}`} aria-expanded={isOpen(item, 'alerts')} onClick={() => toggle(item, 'alerts')}>Edit alerts</Button>}
        {canManageAccess && <Button size="sm" variant="secondary" disabled={busy || alertsBusy} aria-label={`Revoke ${item.name ?? 'credential'}`} aria-expanded={isOpen(item, 'revoke')} onClick={() => toggle(item, 'revoke')}>Revoke</Button>}
      </>}
      panel={isOpen(item, 'alerts') && alerts?.canManage ? <IncidentDestinationsForm state={alerts} path={incidents.path} busy={alertsBusy} setBusy={setAlertsBusy} onRefresh={() => incidents.load(undefined, true)} onCancel={closeAlerts}
        onSaved={next => { incidents.setState(next); closeAlerts(); }} /> : isOpen(item, 'revoke') && <ConfirmInline label={`Revoke ${item.name ?? 'credential'}`} message={`Revoke ${item.name ?? 'this credential'}? Its token stops working. You cannot undo this.`} confirmLabel="Revoke" busy={busy}
        onConfirm={() => void act(async () => {
          const current = generation.current;
          await post(`${base}/${item.id}/revoke`, { operationId: crypto.randomUUID() });
          if (current !== generation.current) return;
          // Marked here as well, so the row moves even when the reload fails.
          const mark = (row: RecordRow) => row.id === item.id ? { ...row, revoked_at: new Date().toISOString() } : row;
          flushSync(() => {
            setData(previous => previous?.selection === selection ? { ...previous, items: previous.items.map(mark), confirmed: previous.confirmed.map(mark) } : previous);
            setPanel(current => current?.id === item.id ? null : current);
            setRevokedNotice(`${item.name ?? 'Credential'} revoked.`);
          });
          // The focused button left with its row, and the reload can drop the Revoked list too, so the page takes the
          // focus. Focus the person moved elsewhere stays there.
          if (document.activeElement === document.body) section.current?.focus({ preventScroll: true });
          await reload();
        }, 'telemetry:revoke')} onCancel={() => setPanel(null)} />} />)}</DividedList>}
    {revoked.length > 0 && <EvidenceDisclosure label={`Revoked (${revoked.length})`}>
      <DividedList card>{revoked.map(item => <DetailRow key={item.id} title={item.name} meta={`${item.environment} · Revoked`} />)}</DividedList>
    </EvidenceDisclosure>}
    {configured && <SignalsHandoff key={`${orgId}:${projectId}`} orgId={orgId} projectId={projectId} />}
    <GitHubIntake key={`github:${orgId}:${projectId}`} orgId={orgId} projectId={projectId} />
    </div>
  </section>;
}
