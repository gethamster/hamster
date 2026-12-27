import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Bell } from 'lucide-react';
import { useAuth } from './auth/AuthBoundary';
import { settingsQueryKey } from './workspace-query-keys.mjs';
import { Choice, Field, formClass, reloadWarning } from './admin/AdminControls';
import { SignalTime } from './SignalList';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { Checkbox } from './components/ui/checkbox';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PanelAddAction } from './components/PanelAddAction';
import { PageAddAction } from './components/PageAddAction';
import { EmptyList } from './components/EmptyList';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { LoadingPulse } from './components/LoadingPulse';
import { SettingsStatus, SettingsActions, SettingsRow } from './components/SettingsSection';
import { failedReadOutcome, isTransientError, userMessage } from './api-errors.mjs';
import { runAction } from './run-action';
import { AlertDestinations } from './AlertDestinations';
import { loadAlerts, saveAlert, removeAlert, signalName, type AlertInput, type AlertRule, type AlertSettings } from './alert-settings';

function inputFor(rule: AlertRule): AlertInput {
  const { name, projectId, agentId, destinationId, environment, service, kind, message, statusCode, threshold, windowSeconds, durationSeconds, enabled } = rule;
  return { name, projectId, agentId, destinationId, environment, service, kind, message, statusCode, threshold, windowSeconds, durationSeconds, enabled };
}
function minutes(seconds: number) {
  const value = seconds / 60;
  return `${value} ${value === 1 ? 'minute' : 'minutes'}`;
}
function condition(rule: AlertRule) {
  const source = rule.kind === 'log_count' ? `Log message “${rule.message}”` : `HTTP ${rule.statusCode}`;
  const duration = rule.durationSeconds ? ` for ${minutes(rule.durationSeconds)}` : '';
  return `${source} above ${rule.threshold} in ${minutes(rule.windowSeconds)}${duration}`;
}
function delivery(rule: AlertRule) {
  if (rule.deliveryPending) return `Delivery pending${rule.lastDeliveryError ? ` · last problem: ${rule.lastDeliveryError}` : ''}`;
  if (rule.lastDeliveryError) return rule.lastDeliveryError;
  if (rule.lastDeliveryAt) return <>Last delivered <SignalTime value={rule.lastDeliveryAt} /></>;
  return 'No notifications yet';
}

export function Alerts({ onOpenAgents, projectId, initial, onCreated, showDestinations = true, showHeading = true, actionTarget }: {
  onOpenAgents: () => void;
  projectId?: string;
  initial?: AlertInput;
  onCreated?: () => void;
  showDestinations?: boolean;
  showHeading?: boolean;
  /** The containing list page owns its header action placement. Settings keeps its panel add action. */
  actionTarget?: HTMLElement | null;
}) {
  const { session } = useAuth();
  const userId = session.user.id;
  const queryClient = useQueryClient();
  const alertsKey = useMemo(() => settingsQueryKey('', '', userId, 'alerts'), [userId]);
  const [form, setForm] = useState<{ id?: string; input: AlertInput; contextual?: boolean } | null>(() => initial ? { input: initial, contextual: true } : null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [loadError, setLoadError] = useState('');
  const [refusal, setRefusal] = useState('');
  const [retryable, setRetryable] = useState(false);
  const [formError, setFormError] = useState('');
  const [actionError, setActionError] = useState('');
  const [busy, setBusy] = useState(false);
  const mounted = useRef(true);
  const mutating = useRef(false);

  function readFailed(failure: unknown, started: boolean) {
    if (!mounted.current) return;
    const shown = queryClient.getQueryData(alertsKey) != null;
    const outcome = failedReadOutcome(failure, { shown, started });
    if (outcome === 'refused') {
      queryClient.setQueryData(alertsKey, null);
      setRefusal(userMessage(failure));
      setLoadError('');
      setRetryable(false);
      setForm(null);
    } else if (outcome === 'in-place') {
      setLoadError(userMessage(failure));
      setRetryable(isTransientError(failure));
    } else if (outcome === 'toast') {
      reloadWarning('alerts', 'alerts:reload', failure);
    }
  }

  const alertsQuery = useQuery<AlertSettings | null>({
    queryKey: alertsKey,
    staleTime: 30_000,
    retry: false,
    refetchInterval: busy ? false : 15_000,
    refetchIntervalInBackground: false,
    queryFn: async ({ signal }) => {
      try {
        const next = await loadAlerts(signal);
        if (mounted.current && !signal.aborted) {
          setLoadError('');
          setRefusal('');
          setRetryable(false);
        }
        return next;
      } catch (failure) {
        if (mounted.current && !signal.aborted) {
          readFailed(failure, false);
        }
        throw failure;
      }
    },
  });
  const data = alertsQuery.data ?? null;
  const refused = !!refusal;
  const displayedLoadError = refusal || loadError;

  async function refresh(started = false) {
    try {
      await alertsQuery.refetch({ throwOnError: true });
    } catch (failure) {
      if (mounted.current) readFailed(failure, started);
    }
  }
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  useEffect(() => {
    setLoadError('');
    setRefusal('');
    setRetryable(false);
  }, [alertsKey]);

  async function act(work: () => Promise<void>, formAction = false) {
    if (mutating.current) return;
    mutating.current = true;
    setBusy(true); setFormError(''); setActionError('');
    try {
      await runAction(work, {
        ...(formAction ? { onFormError: (message: string) => { if (mounted.current) setFormError(message); } } : { toastId: 'alerts:action' }),
        onUncertain: message => { if (mounted.current) (formAction ? setFormError : setActionError)(message); },
      });
    } finally { mutating.current = false; if (mounted.current) setBusy(false); }
  }
  useEffect(() => {
    if (initial) {
      setForm({ input: initial, contextual: true });
      setFormError('');
    }
  }, [initial]);
  const visible = data && {
    ...data,
    items: data.items.filter(rule => !projectId || rule.projectId === projectId),
    projects: data.projects.filter(project => !projectId || project.id === projectId),
  };

  function accepted(rule: AlertRule) {
    queryClient.setQueryData<AlertSettings | null>(alertsKey, current => current && { ...current, items: [...current.items.filter(item => item.id !== rule.id), rule] });
  }
  function begin(rule?: AlertRule) {
    setDeleting(null); setFormError(''); setActionError('');
    const selectedProject = projectId ?? data?.projects[0]?.id ?? '';
    setForm(rule ? { id: rule.id, input: inputFor(rule) } : { input: {
      name: '', projectId: selectedProject, agentId: data?.agents.find(agent => agent.projectIds.includes(selectedProject))?.id ?? '',
      environment: 'production', service: '', kind: 'log_count', message: '', threshold: 0,
      windowSeconds: 60, durationSeconds: 0, enabled: true,
    } });
  }

  const page = actionTarget !== undefined;
  const addAction = <PanelAddAction label="Add alert" open={form !== null} disabled={busy || !visible?.projects.length}
    onToggle={() => { if (form) { setForm(null); setFormError(''); } else begin(); }} />;
  return <section className={page ? 'flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto' : 'grid gap-5'} aria-label="Alerts" aria-busy={busy || (!data && !displayedLoadError)}>
    {actionTarget && createPortal(<PageAddAction label="Add alert" disabled={busy || !!form || !visible?.projects.length} onClick={() => begin()} />, actionTarget)}
    {showHeading && <PanelContentHeader title="Alerts" actions={!page && !refused ? addAction : undefined} />}
    {displayedLoadError && <div role="alert" className="grid gap-2 text-sm text-destructive"><p>{displayedLoadError}</p>{!refused && retryable && <Button variant="secondary" size="sm" className="justify-self-start" onClick={() => { setLoadError(''); void refresh(true); }}>Try again</Button>}</div>}
    {!data && !displayedLoadError && <LoadingPulse label="Loading alerts…" />}
    {actionError && <p role="alert" className="text-sm text-destructive">{actionError}</p>}
    {visible && <>
      {!page && !showHeading && addAction}
      {!visible.projects.length && !page && <SettingsStatus label="No projects available for alerts" />}
      {form && <AlertForm key={form.id ?? 'new'} initial={form.input} contextual={form.contextual} data={visible} busy={busy} error={formError} onOpenAgents={onOpenAgents}
        onCancel={() => { setForm(null); setFormError(''); if (page) onCreated?.(); }}
        onSave={(input, operationId) => void act(async () => {
          const saved = await saveAlert(input, form.id, operationId);
          if (!mounted.current) return;
          accepted(saved); setForm(null); onCreated?.(); await refresh(true);
        }, true)} />}
      {!form && !visible.items.length && (page
        ? <EmptyList message={visible.projects.length ? 'No alerts configured' : 'No projects available for alerts'} />
        : visible.projects.length > 0 && <SettingsStatus label="No alerts configured" />)}
      {visible.items.length > 0 && <DividedList card>{visible.items.map(rule => {
        const project = visible.projects.find(item => item.id === rule.projectId);
        const agent = visible.agents.find(item => item.id === rule.agentId);
        const destination = visible.destinations.find(item => item.id === rule.destinationId);
        return <DetailRow key={rule.id} icon={<Bell size={16} />} title={rule.name}
          meta={`${project?.name ?? 'Unavailable project'} · ${rule.service} · ${rule.environment} · ${rule.enabled ? 'Enabled' : 'Paused'}`}
          actions={<>
            <Button variant="secondary" size="sm" disabled={busy} onClick={() => void act(async () => {
              const saved = await saveAlert({ ...inputFor(rule), enabled: !rule.enabled }, rule.id);
              if (mounted.current) { accepted(saved); await refresh(true); }
            })}>{rule.enabled ? 'Pause' : 'Enable'}</Button>
            <Button variant="secondary" size="sm" disabled={busy} onClick={() => begin(rule)}>Edit</Button>
            <Button variant="secondary" size="sm" disabled={busy} aria-expanded={deleting === rule.id} onClick={() => { setForm(null); setDeleting(deleting === rule.id ? null : rule.id); setActionError(''); }}>Delete</Button>
          </>}
          panel={deleting === rule.id && <ConfirmInline label={`Delete ${rule.name}`} message={`Delete ${rule.name}? Future notifications for this alert will stop.`}
            confirmLabel="Delete" busy={busy} onCancel={() => setDeleting(null)} onConfirm={() => void act(async () => {
              await removeAlert(rule.id);
              if (mounted.current) { queryClient.setQueryData<AlertSettings | null>(alertsKey, current => current && { ...current, items: current.items.filter(item => item.id !== rule.id) }); setDeleting(null); await refresh(true); }
            })} />}>
          <div className="grid gap-1 text-sm break-words">
            <p>{condition(rule)}</p>
            <p>Send to <strong className="font-medium">{agent?.label ?? destination?.name ?? 'Destination unavailable'}</strong></p>
            <p className="text-muted-foreground">{delivery(rule)}</p>
            {rule.lastEvaluatedAt && <p className="text-muted-foreground">Last checked <SignalTime value={rule.lastEvaluatedAt} />{rule.lastValue !== null ? ` · Count ${rule.lastValue}` : ''}</p>}
          </div>
        </DetailRow>;
      })}</DividedList>}
      {showDestinations && <AlertDestinations destinations={visible.destinations} alerts={visible.items} onEditAlert={begin} onChanged={() => refresh(true)} />}
    </>}
  </section>;
}

function AlertForm({ initial, contextual = false, data, busy, error, onSave, onOpenAgents, onCancel }: {
  initial: AlertInput; contextual?: boolean; data: AlertSettings; busy: boolean; error: string;
  onSave: (input: AlertInput, operationId: string) => void; onOpenAgents: () => void;
  onCancel?: () => void;
}) {
  const [input, setInput] = useState(initial);
  const [editingCondition, setEditingCondition] = useState(!contextual);
  const operation = useRef(crypto.randomUUID());
  function update(next: AlertInput) { operation.current = crypto.randomUUID(); setInput(next); }
  const agents = data.agents.filter(agent => agent.projectIds.includes(input.projectId));
  const selected = input.destinationId ? `destination:${input.destinationId}` : input.agentId ? `agent:${input.agentId}` : '';
  const recipients = [...agents.map(agent => ({ id: `agent:${agent.id}`, name: `${agent.label} · ${agent.webhookHost}` })), ...data.destinations.map(destination => ({ id: `destination:${destination.id}`, name: `${destination.name} · ${destination.host}` }))];
  const eligible = recipients.some(recipient => recipient.id === selected);
  const errorId = 'alert-form-error';
  const enabledId = useId();
  return <form className={formClass} aria-label={contextual ? 'Create alert' : initial.name ? `Edit ${initial.name}` : 'New alert'} aria-describedby={error ? errorId : undefined}
    onSubmit={event => { event.preventDefault(); if (eligible) onSave(input, operation.current); }}>
    <Field label="Name"><Input required autoFocus maxLength={120} value={input.name} disabled={busy} onChange={event => update({ ...input, name: event.target.value })} /></Field>
    {contextual && !editingCondition && <div className="grid gap-2">
      <p>{data.projects.find(project => project.id === input.projectId)?.name} · {input.service} · {input.environment}</p>
      <p>{input.kind === 'http_status_count' ? `HTTP ${input.statusCode} count` : `Log message “${input.message}”`}</p>
      <Button type="button" variant="link" className="justify-self-start p-0" onClick={() => setEditingCondition(true)}>Edit condition</Button>
    </div>}
    {editingCondition && <>
      <Choice label="Project" value={input.projectId} disabled={busy} items={data.projects} onValueChange={projectId => update({ ...input, projectId,
        agentId: data.agents.find(agent => agent.projectIds.includes(projectId))?.id ?? null, destinationId: null,
      })} />
      <Field label="Environment"><Input required {...signalName} value={input.environment} disabled={busy} onChange={event => update({ ...input, environment: event.target.value })} /></Field>
      <Field label="Service"><Input required {...signalName} value={input.service} disabled={busy} onChange={event => update({ ...input, service: event.target.value })} /></Field>
      <div className="grid gap-1">
        <Choice label="Condition" value={input.kind} disabled={busy} items={[{ id: 'log_count', name: 'Log message count' }, { id: 'http_status_count', name: 'HTTP status count' }]}
          onValueChange={kind => update({ ...input, kind: kind as AlertInput['kind'], message: kind === 'log_count' ? '' : undefined, statusCode: kind === 'http_status_count' ? 500 : undefined })} />
        {input.kind === 'http_status_count' && <p className="text-sm text-muted-foreground">Includes calls this service makes.</p>}
      </div>
      {input.kind === 'log_count'
        ? <Field label="Exact message"><Input required maxLength={2048} value={input.message ?? ''} disabled={busy} onChange={event => update({ ...input, message: event.target.value })} /></Field>
        : <Field label="HTTP status"><Input required type="number" min={100} max={599} step={1} value={input.statusCode ?? ''} disabled={busy} onChange={event => update({ ...input, statusCode: event.target.valueAsNumber })} /></Field>}
    </>}
    {data.projects.find(project => project.id === input.projectId)?.platform && <p className="text-sm text-muted-foreground">Alert rules in this project count platform records only. Failures of added applications open incidents.</p>}
    <Field label="Count above"><Input required type="number" min={0} step={1} value={Number.isFinite(input.threshold) ? input.threshold : ''} disabled={busy} onChange={event => update({ ...input, threshold: event.target.valueAsNumber })} /></Field>
    <Field label="Lookback (minutes)"><Input required type="number" min={1} max={1440} step={1} value={Number.isFinite(input.windowSeconds) ? input.windowSeconds / 60 : ''} disabled={busy} onChange={event => update({ ...input, windowSeconds: event.target.valueAsNumber * 60 })} /></Field>
    <Field label="Sustained for (minutes)"><Input required type="number" min={0} max={1440} step={1} value={Number.isFinite(input.durationSeconds) ? input.durationSeconds / 60 : ''} disabled={busy} onChange={event => update({ ...input, durationSeconds: event.target.valueAsNumber * 60 })} /></Field>
    <p className="text-sm text-muted-foreground">Use 0 to notify on the first matching evaluation.</p>
    {recipients.length > 0 ? <Choice label="Send to" value={selected} disabled={busy} items={recipients} onValueChange={recipient => {
      const [kind, id] = recipient.split(':');
      update({ ...input, agentId: kind === 'agent' ? id : null, destinationId: kind === 'destination' ? id : null });
    }} /> : <SettingsStatus label="No notification destination for this project" action={<Button type="button" size="sm" variant="secondary" disabled={busy} onClick={onOpenAgents}>Set up agent</Button>} />}
    <SettingsRow label="Enabled" htmlFor={enabledId} control={<Checkbox id={enabledId} checked={input.enabled} disabled={busy} onCheckedChange={enabled => update({ ...input, enabled })} />} />
    {error && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
    <SettingsActions busy={busy} disabled={!eligible} onCancel={onCancel} />
  </form>;
}
