import { Field, formClass } from './admin/AdminControls';
import { Checkbox } from './components/ui/checkbox';
import { Switch } from './components/ui/switch';
import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useAuth } from './auth/AuthBoundary';
import { settingsQueryKey } from './workspace-query-keys.mjs';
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
import { deleteSecret, saveSecret, deleteVariable, loadVariables, saveVariable, type ProjectVariable, type VariableConsumer, type VariableInput } from './variables';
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
  const { session } = useAuth();
  const queryClient = useQueryClient();
  const queryKey = useMemo(() => settingsQueryKey(orgId, projectId, session.user.id, 'variables'), [orgId, projectId, session.user.id]);
  const [form, setForm] = useState<VariableInput | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [secret, setSecret] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [errorTarget, setErrorTarget] = useState('variables');
  const mounted = useRef(true);
  const errorId = useId();
  const secretStoreId = useId();

  useEffect(() => {
    mounted.current = true;
    setError('');
    return () => { mounted.current = false; };
  }, [queryKey]);

  const query = useQuery({
    queryKey,
    retry: false,
    queryFn: async ({ signal }) => {
      try {
        const data = await loadVariables(orgId, projectId, signal);
        if (mounted.current && !signal.aborted) setError('');
        return data;
      } catch (failure) {
        if (!signal.aborted && mounted.current) setError(userMessage(failure));
        throw failure;
      }
    },
  });

  const records = query.data?.variables ?? null;
  const secretsAvailable = !!query.data?.buildSecretsAvailable;
  const load = () => query.refetch();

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
    if (mounted.current) {
      queryClient.setQueryData(queryKey, (current: { variables: ProjectVariable[]; buildSecretsAvailable?: boolean } | undefined) => ({
        buildSecretsAvailable: current?.buildSecretsAvailable ?? false,
        variables: [...(current?.variables ?? []).filter(record => record.id !== saved.id), saved],
      }));
      setForm(null);
    }
  }
  async function remove(record: ProjectVariable) {
    await (record.kind === 'secret' ? deleteSecret : deleteVariable)(orgId, projectId, record);
    if (mounted.current) {
      queryClient.setQueryData(queryKey, (current: { variables: ProjectVariable[]; buildSecretsAvailable?: boolean } | undefined) => ({
        buildSecretsAvailable: current?.buildSecretsAvailable ?? false,
        variables: (current?.variables ?? []).filter(item => item.id !== record.id),
      }));
    }
  }
  return <div className="grid gap-6" aria-busy={busy}>
    <PanelContentHeader title="Variables and secrets" actions={<>
      {(!form || secret) && secretsAvailable && <PanelAddAction label="Add secret" open={!!form && secret} disabled={busy || !records} onToggle={() => form ? setForm(null) : begin(undefined, true)} />}
      {(!form || !secret) && <PanelAddAction label="Add variable" open={!!form && !secret} disabled={busy || !records} onToggle={() => form ? setForm(null) : begin()} />}
    </>} />
    {records && !secretsAvailable && <div id={secretStoreId}><SettingsStatus label="Secret store unavailable" /></div>}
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
    {records?.length === 0 && !form && <SettingsStatus label="No variables or secrets configured" />}
    {!!records?.length && <DividedList card>{[...records].sort((a, b) => a.environment.localeCompare(b.environment) || a.name.localeCompare(b.name)).map(record =>
      <DetailRow key={record.id} icon={record.kind === 'secret' ? <KeyRound size={16} /> : <Braces size={16} />} title={record.name}
        meta={`${record.environment || 'Project default'} · ${record.consumers.length ? record.consumers.map(value => consumers.find(consumer => consumer.value === value)?.label).join(', ') : 'No consumers'}`}
        actions={<><Button variant="ghost" size="sm" disabled={busy || record.kind === 'secret' && !secretsAvailable}
          aria-describedby={record.kind === 'secret' && !secretsAvailable ? secretStoreId : undefined} onClick={() => begin(record)}>{record.kind === 'secret' ? 'Replace' : 'Edit'}</Button>
          <Button variant="ghost" size="sm" disabled={busy || record.kind === 'secret' && !secretsAvailable}
            aria-describedby={record.kind === 'secret' && !secretsAvailable ? secretStoreId : undefined}
            aria-expanded={deleting === record.id} onClick={() => setDeleting(deleting === record.id ? null : record.id)}>Delete</Button></>}
        panel={deleting === record.id && <ConfirmInline label={`Delete ${record.name}`} message={`Delete ${record.name}? You cannot undo this.`} confirmLabel="Delete" busy={busy}
          onConfirm={() => void act(() => remove(record), '', 'variables:delete')} onCancel={() => setDeleting(null)} />}>
        {record.kind === 'variable' && <code className="font-mono text-xs text-muted-foreground wrap-anywhere whitespace-pre-wrap">{record.value}</code>}
      </DetailRow>)}</DividedList>}
    </SettingsSection>
  </div>;
}
