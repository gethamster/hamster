import { Field, formClass } from './admin/AdminControls';
import { Checkbox } from './components/ui/checkbox';
import { useEffect, useId, useRef, useState } from 'react';
import { Braces, KeyRound } from 'lucide-react';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { Textarea } from './components/ui/textarea';
import { PanelAddAction } from './components/PanelAddAction';
import { PanelContentHeader } from './components/PanelContentHeader';
import { ProjectSettings, type ProjectSettingsProps } from './components/ProjectSettings';
import { SettingsRow, SettingsSection, SettingsStatus, SettingsActions } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { StatusRegion } from './components/StatusRegion';
import { LoadingPulse } from './components/LoadingPulse';
import { deleteSecret, saveSecret, deleteVariable, loadVariables, saveVariable, saveDeliveryVariableEnvironment, savePreviewLinks, type DeliveryVariableEnvironment, type PreviewLinks, type ProjectVariable, type VariableConsumer, type VariableInput } from './variables';
import { userMessage } from "./api-errors.mjs";
import { runAction } from './run-action';

const consumers: { value: VariableConsumer; label: string }[] = [
  { value: 'delivery', label: 'Delivery' }, { value: 'build', label: 'Build' },
  { value: 'publication', label: 'Publication' }, { value: 'deployment', label: 'Deployment' },
];

export function ProjectVariables(props: ProjectSettingsProps) {
  return <ProjectSettings {...props} title="Variables and secrets" empty="No project available" showHeader={false}>
    {projectId => <Variables orgId={props.orgId} projectId={projectId} />}
  </ProjectSettings>;
}

function Variables({ orgId, projectId }: { orgId: string; projectId: string }) {
  const [records, setRecords] = useState<ProjectVariable[] | null>(null);
  const [deliveryEnvironment, setDeliveryEnvironment] = useState<DeliveryVariableEnvironment | null>(null);
  const [previewLinks, setPreviewLinks] = useState<PreviewLinks | null>(null);
  const [environmentName, setEnvironmentName] = useState('');
  const [form, setForm] = useState<VariableInput | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [secret, setSecret] = useState(false);
  const [secretsAvailable, setSecretsAvailable] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [errorTarget, setErrorTarget] = useState('variables');
  const mounted = useRef(true);
  const errorId = useId();
  async function load(signal?: AbortSignal) {
    const data = await loadVariables(orgId, projectId, signal);
    if (mounted.current && !signal?.aborted) { setRecords(data.variables); setSecretsAvailable(!!data.buildSecretsAvailable); setDeliveryEnvironment(data.deliveryEnvironment); setPreviewLinks(data.previewLinks ?? null); setEnvironmentName(data.deliveryEnvironment.name); }
  }
  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    load(controller.signal).catch(failure => { if (!controller.signal.aborted) setError(userMessage(failure)); });
    return () => { mounted.current = false; controller.abort(); };
  }, [orgId, projectId]);

  async function act(operation: () => Promise<void>, message = '', toastId?: string, target = 'variables') {
    if (busy) return;
    setBusy(true); setError(''); setNotice(''); setErrorTarget(target);
    try { if (await runAction(operation, { toastId, onFormError: said => { if (mounted.current) setError(said); }, onUncertain: said => { if (mounted.current) setError(said); } }) === 'ok' && mounted.current) setNotice(message); }
    finally { if (mounted.current) setBusy(false); }
  }
  function begin(record?: ProjectVariable, isSecret = false) {
    setSecret(record?.kind === 'secret' || isSecret);
    setError(''); setNotice('');
    setForm(record ? { name: record.name, environment: record.environment, value: record.value ?? '', consumers: [...record.consumers], expectedRevision: record.revision }
      : { name: '', environment: '', value: '', consumers: isSecret ? ['build'] : [] });
  }
  async function save() {
    if (!form) return;
    const saved = await (secret ? saveSecret : saveVariable)(orgId, projectId, form);
    if (mounted.current) { setRecords(current => [...(current ?? []).filter(record => record.id !== saved.id), saved]); setForm(null); }
  }
  async function remove(record: ProjectVariable) {
    await (record.kind === 'secret' ? deleteSecret : deleteVariable)(orgId, projectId, record);
    if (mounted.current) setRecords(current => current?.filter(item => item.id !== record.id) ?? []);
  }
  return <div className="grid gap-6" aria-busy={busy}>
    <PanelContentHeader title="Variables and secrets" actions={<>
      {(!form || secret) && secretsAvailable && <PanelAddAction label="Add secret" open={!!form && secret} disabled={busy || !records} onToggle={() => form ? setForm(null) : begin(undefined, true)} />}
      {(!form || !secret) && <PanelAddAction label="Add variable" open={!!form && !secret} disabled={busy || !records} onToggle={() => form ? setForm(null) : begin()} />}
    </>} />
    <SettingsSection className="gap-3">
    {error && errorTarget === 'variables' && !form && <div className="grid gap-2"><p role="alert" className="text-sm text-destructive">{error}</p>{!records && <Button variant="secondary" size="sm" className="justify-self-start" onClick={() => { setError(''); void load().catch(failure => setError(userMessage(failure))); }}>Try again</Button>}</div>}
    <StatusRegion className={notice ? 'text-sm' : 'sr-only'}>{notice}</StatusRegion>
    {form && <form className={formClass} aria-describedby={error && errorTarget === 'variables' ? errorId : undefined} onSubmit={event => { event.preventDefault(); void act(save, secret ? 'Secret saved. Save Releases settings to bind this version.' : undefined); }}>
      <Field label="Name"><Input required autoFocus maxLength={128} pattern="[A-Z_][A-Z0-9_]*" value={form.name}
        disabled={busy || form.expectedRevision !== undefined} onChange={event => setForm({ ...form, name: event.target.value })} /></Field>
      <Field label="Environment"><Input maxLength={128} placeholder="Project default" value={form.environment}
        disabled={busy || form.expectedRevision !== undefined} onChange={event => setForm({ ...form, environment: event.target.value })} /></Field>
      {secret ? <Field label={form.expectedRevision ? 'Replacement secret' : 'Secret value'}><Input type="password" autoComplete="new-password" required maxLength={65536}
        value={form.value} disabled={busy} onChange={event => setForm({ ...form, value: event.target.value })} /></Field>
        : <Field label="Value"><Textarea aria-label="Value" rows={3} maxLength={65536}
        value={form.value} disabled={busy} onChange={event => setForm({ ...form, value: event.target.value })} /></Field>}
      <SettingsRow label="Available to" control={<div className="flex flex-wrap gap-4" role="group" aria-label="Available to">{consumers.filter(consumer => !secret || consumer.value !== 'delivery').map(consumer => <label key={consumer.value} className="flex items-center gap-2 text-sm">
          <Checkbox checked={form.consumers.includes(consumer.value)} disabled={busy} onCheckedChange={checked => setForm({ ...form,
            consumers: checked ? [...form.consumers, consumer.value] : form.consumers.filter(value => value !== consumer.value) })} />{consumer.label}
        </label>)}</div>} />
      {form.consumers.some(value => ['build', 'publication', 'deployment'].includes(value)) && <p className="text-sm text-muted-foreground">Release values apply when Releases settings are saved.</p>}
      {form.consumers.includes('delivery') && <p className="text-sm text-muted-foreground">Delivery values apply when a new thread environment starts.</p>}
      {error && errorTarget === 'variables' && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
      <SettingsActions busy={busy} submitLabel={secret ? 'Save secret' : 'Save variable'} onCancel={() => { setForm(null); setError(''); }} />
    </form>}
    {!records && !error && <LoadingPulse label="Loading…" />}
    {records?.length === 0 && !form && <SettingsStatus label="No variables configured" />}
    {!!records?.length && <DividedList card>{[...records].sort((a, b) => a.environment.localeCompare(b.environment) || a.name.localeCompare(b.name)).map(record =>
      <DetailRow key={record.id} icon={record.kind === 'secret' ? <KeyRound size={16} /> : <Braces size={16} />} title={record.name}
        meta={`${record.environment || 'Project default'} · ${record.consumers.length ? record.consumers.map(value => consumers.find(consumer => consumer.value === value)?.label).join(', ') : 'No consumers'}`}
        actions={<><Button variant="ghost" size="sm" disabled={busy || record.kind === 'secret' && !secretsAvailable}
          aria-describedby={record.kind === 'secret' ? `${errorId}-${record.id}` : undefined} onClick={() => begin(record)}>{record.kind === 'secret' ? 'Replace' : 'Edit'}</Button>
          <Button variant="ghost" size="sm" disabled={busy || record.kind === 'secret' && !secretsAvailable}
            aria-describedby={record.kind === 'secret' && !secretsAvailable ? `${errorId}-${record.id}` : undefined}
            aria-expanded={deleting === record.id} onClick={() => setDeleting(deleting === record.id ? null : record.id)}>Delete</Button></>}
        panel={deleting === record.id && <ConfirmInline label={`Delete ${record.name}`} message={`Delete ${record.name}? You cannot undo this.`} confirmLabel="Delete" busy={busy}
          onConfirm={() => void act(() => remove(record), '', 'variables:delete')} onCancel={() => setDeleting(null)} />}>
        {record.kind === 'variable' ? <code className="break-all whitespace-pre-wrap text-sm">{record.value}</code>
          : <p id={`${errorId}-${record.id}`} className="text-sm text-muted-foreground">Secret values are never shown.{!secretsAvailable && ' The secret store is unavailable, so this secret cannot be replaced or deleted.'}</p>}
      </DetailRow>)}</DividedList>}
    </SettingsSection>
    {(deliveryEnvironment || previewLinks) && <SettingsSection label="Thread environments" className="gap-3">
    {deliveryEnvironment && <form className={formClass} aria-describedby={error && errorTarget === 'delivery' ? errorId : undefined} onSubmit={event => { event.preventDefault(); void act(async () => {
      const saved = await saveDeliveryVariableEnvironment(orgId, projectId, environmentName, deliveryEnvironment.revision);
      if (mounted.current) { setDeliveryEnvironment(saved); setEnvironmentName(saved.name); }
    }, 'Delivery environment saved.', undefined, 'delivery'); }}>
      <Field label="Variable environment"><Input value={environmentName} placeholder="Project default"
        maxLength={128} pattern="[a-zA-Z0-9_.-]*" disabled={busy} list={`delivery-environments-${projectId}`}
        onChange={event => setEnvironmentName(event.target.value)} /></Field>
      <datalist id={`delivery-environments-${projectId}`}>{[...new Set(records?.map(record => record.environment).filter(Boolean) ?? [])].sort().map(name => <option key={name} value={name} />)}</datalist>
      <p className="text-sm text-muted-foreground">Used when a new thread environment starts. Leave empty for project defaults. Values in the selected environment override defaults by name.</p>
      {error && errorTarget === 'delivery' && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
      <SettingsActions busy={busy} disabled={environmentName === deliveryEnvironment.name} submitLabel="Save environment" />
    </form>}
    {previewLinks && <div className={formClass}><div className="grid gap-1">
      <label className="flex items-center gap-2 text-sm font-medium">
        <Checkbox checked={previewLinks.enabled} disabled={busy || !previewLinks.offered} aria-describedby={`preview-links-${projectId}${error && errorTarget === 'preview' ? ` ${errorId}` : ''}`}
          onCheckedChange={enabled => { void act(async () => { const saved = await savePreviewLinks(orgId, projectId, enabled); if (mounted.current) setPreviewLinks(saved); }, 'Preview link setting saved.', 'variables:preview', 'preview'); }} />
        Send a preview link
      </label>
      <p id={`preview-links-${projectId}`} className="text-sm text-muted-foreground">When a delivery changes a web app, the agent starts it and adds a Preview link to the thread. Uses more of the thread's time.{!previewLinks.offered && (previewLinks.sizePage
        ? <> Not available on this instance size. <a className="underline underline-offset-2" href={previewLinks.sizePage} target="_blank" rel="noreferrer">Change it to Small or larger</a>.</>
        : ' Not available: this installation runs no preview service.')}</p>
      {error && errorTarget === 'preview' && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
    </div></div>}
    </SettingsSection>}
  </div>;
}
