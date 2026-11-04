import { useEffect, useRef, useState } from 'react';
import { Braces, KeyRound } from 'lucide-react';
import { useAuth } from './auth/AuthBoundary';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PanelAddAction } from './components/PanelAddAction';
import { PillPicker } from './components/PillPicker';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { deleteSecret, saveSecret, deleteVariable, loadVariables, saveVariable, saveDeliveryVariableEnvironment, type DeliveryVariableEnvironment, type ProjectVariable, type VariableConsumer, type VariableInput } from './variables';

const consumers: { value: VariableConsumer; label: string }[] = [
  { value: 'delivery', label: 'Delivery' }, { value: 'build', label: 'Build' },
  { value: 'publication', label: 'Publication' }, { value: 'deployment', label: 'Deployment' },
];

export function ProjectVariables({ orgId, projectId }: { orgId: string; projectId: string }) {
  const { session } = useAuth();
  const projects = session.projects.filter(project => project.orgId === orgId);
  const [selected, setSelected] = useState(projectId);
  const current = projects.find(project => project.id === selected) ?? projects[0];
  return <section className="grid gap-5" aria-label="Variables and Secrets">
    <PanelContentHeader title="Variables and Secrets" />
    {current ? <>
      <PillPicker ariaLabel="Project" variant="field" value={current.id} onChange={setSelected}
        options={projects.map(project => ({ value: project.id, label: project.name }))} />
      <Variables key={`${orgId}:${current.id}`} orgId={orgId} projectId={current.id} />
    </> : <p className="text-sm text-muted-foreground">Create a project to configure its variables.</p>}
  </section>;
}

function Variables({ orgId, projectId }: { orgId: string; projectId: string }) {
  const [records, setRecords] = useState<ProjectVariable[] | null>(null);
  const [deliveryEnvironment, setDeliveryEnvironment] = useState<DeliveryVariableEnvironment | null>(null);
  const [environmentName, setEnvironmentName] = useState('');
  const [form, setForm] = useState<VariableInput | null>(null);
  const [secret, setSecret] = useState(false);
  const [secretsAvailable, setSecretsAvailable] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    loadVariables(orgId, projectId, controller.signal).then(data => { if (mounted.current) { setRecords(data.variables); setSecretsAvailable(!!data.buildSecretsAvailable); setDeliveryEnvironment(data.deliveryEnvironment); setEnvironmentName(data.deliveryEnvironment.name); } })
      .catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => { mounted.current = false; controller.abort(); };
  }, [orgId, projectId]);

  async function act(operation: () => Promise<void>, message: string) {
    if (busy) return;
    setBusy(true); setError(''); setNotice('');
    try { await operation(); if (mounted.current) setNotice(message); }
    catch (failure) { if (mounted.current) setError((failure as Error).message); }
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
  return <div className="grid gap-4" aria-busy={busy}>
    {deliveryEnvironment && <form className="grid gap-2" onSubmit={event => { event.preventDefault(); void act(async () => {
      const saved = await saveDeliveryVariableEnvironment(orgId, projectId, environmentName, deliveryEnvironment.revision);
      if (mounted.current) { setDeliveryEnvironment(saved); setEnvironmentName(saved.name); }
    }, 'Delivery environment saved.'); }}>
      <label className="grid gap-1 text-sm">Delivery environment<Input value={environmentName} placeholder="Project default"
        maxLength={128} pattern="[a-zA-Z0-9_.-]*" disabled={busy} list={`delivery-environments-${projectId}`}
        onChange={event => setEnvironmentName(event.target.value)} /></label>
      <datalist id={`delivery-environments-${projectId}`}>{[...new Set(records?.map(record => record.environment).filter(Boolean) ?? [])].sort().map(name => <option key={name} value={name} />)}</datalist>
      <p className="text-sm text-muted-foreground">Used when a new delivery environment starts. Leave empty for project defaults. Values in the selected environment override defaults by name.</p>
      <div><Button type="submit" size="sm" disabled={busy || environmentName === deliveryEnvironment.name}>Save environment</Button></div>
    </form>}
    <PanelAddAction label="Add variable" open={form !== null} disabled={busy} onToggle={() => form ? setForm(null) : begin()} />
    {secretsAvailable && !form && <div><Button variant="outline" size="sm" onClick={() => begin(undefined, true)} disabled={busy}>Add secret</Button></div>}
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {form && <form className="grid gap-3" onSubmit={event => { event.preventDefault(); void act(save, secret ? 'Secret saved. Save Releases settings to bind this version.' : 'Variable saved.'); }}>
      <label className="grid gap-1 text-sm">Name<Input required autoFocus maxLength={128} pattern="[A-Z_][A-Z0-9_]*" value={form.name}
        disabled={busy || form.expectedRevision !== undefined} onChange={event => setForm({ ...form, name: event.target.value })} /></label>
      <label className="grid gap-1 text-sm">Environment<Input maxLength={128} placeholder="Project default" value={form.environment}
        disabled={busy || form.expectedRevision !== undefined} onChange={event => setForm({ ...form, environment: event.target.value })} /></label>
      {secret ? <label className="grid gap-1 text-sm">{form.expectedRevision ? 'Replacement secret' : 'Secret value'}<Input aria-label="Secret value" type="password" autoComplete="new-password" required maxLength={65536}
        value={form.value} disabled={busy} onChange={event => setForm({ ...form, value: event.target.value })} /></label>
        : <label className="grid gap-1 text-sm">Value<textarea aria-label="Value" rows={3} maxLength={65536} className="rounded-lg border border-input bg-[var(--surface-control)] p-2 text-sm"
        value={form.value} disabled={busy} onChange={event => setForm({ ...form, value: event.target.value })} /></label>}
      <fieldset className="grid gap-2"><legend className="mb-2 text-sm">Available to</legend>
        <div className="flex flex-wrap gap-4">{consumers.filter(consumer => !secret || consumer.value !== 'delivery').map(consumer => <label key={consumer.value} className="flex items-center gap-2 text-sm">
          <input type="checkbox" checked={form.consumers.includes(consumer.value)} disabled={busy} onChange={event => setForm({ ...form,
            consumers: event.target.checked ? [...form.consumers, consumer.value] : form.consumers.filter(value => value !== consumer.value) })} />{consumer.label}
        </label>)}</div>
      </fieldset>
      {form.consumers.some(value => ['build', 'publication', 'deployment'].includes(value)) && <p className="text-sm text-muted-foreground">Release values apply when Releases settings are saved.</p>}
      {form.consumers.includes('delivery') && <p className="text-sm text-muted-foreground">Delivery values apply when a new delivery environment starts.</p>}
      <div><Button type="submit" size="sm" disabled={busy}>{secret ? 'Save secret' : 'Save variable'}</Button></div>
    </form>}
    {!records && !error && <p role="status" className="text-sm text-muted-foreground">Loading…</p>}
    {records?.length === 0 && !form && <p className="text-sm text-muted-foreground">No variables configured for this project.</p>}
    {!!records?.length && <DividedList>{[...records].sort((a, b) => a.environment.localeCompare(b.environment) || a.name.localeCompare(b.name)).map(record =>
      <DetailRow key={record.id} icon={record.kind === 'secret' ? <KeyRound size={16} /> : <Braces size={16} />} title={record.name}
        meta={`${record.environment || 'Project default'} · ${record.consumers.length ? record.consumers.map(value => consumers.find(consumer => consumer.value === value)?.label).join(', ') : 'No consumers'}`}
        actions={(record.kind === 'variable' || secretsAvailable) && <><Button variant="ghost" size="sm" disabled={busy} onClick={() => begin(record)}>{record.kind === 'secret' ? 'Replace' : 'Edit'}</Button>
          <Button variant="ghost" size="sm" disabled={busy} onClick={() => void act(() => remove(record), record.kind === 'secret' ? 'Secret revoked.' : 'Variable deleted.')}>Delete</Button></>}>
        {record.kind === 'variable' && <code className="break-all whitespace-pre-wrap text-sm">{record.value}</code>}
      </DetailRow>)}</DividedList>}
  </div>;
}
