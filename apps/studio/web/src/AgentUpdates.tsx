import { useEffect, useId, useRef, useState } from 'react';
import { AlertCircle, Bell, Check, CheckCircle2, Copy, Plus, Webhook as WebhookIcon } from 'lucide-react';
import { Button } from './components/ui/button';
import { Checkbox } from './components/ui/checkbox';
import { Input } from './components/ui/input';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { SettingsActions, SettingsRow } from './components/SettingsSection';
import { StatusRegion } from './components/StatusRegion';
import { Field, formClass, reloadWarning } from './admin/AdminControls';
import { NotificationLevel, type NotificationLevelInfo, type NotificationProfile } from './NotificationLevel';
import { AgentWebhook, WEBHOOK_EVENT_KINDS } from './AgentWebhook';
import {
  createStandaloneWebhook,
  loadAgentWebhook,
  loadUpdates,
  removeAgentWebhook,
  saveNotificationProfile,
  sendUpdatesTest,
  testAgentWebhook,
  type AgentWebhook as AgentWebhookData,
  type UpdatesDestination,
  type UpdatesState,
  type WebhookEvent,
} from './agent-connections';
import { dedupeDestinations, testable, testOutcome, updatesLast, updatesSummary } from './updates-status.mjs';
import { toast } from './components/ui/sonner';
import { failedReadOutcome, userMessage } from './api-errors.mjs';
import { PRODUCT_NAME } from './product-name.mjs';
import { runAction } from './run-action';

const UPDATES_PROMPT = `Set up ${PRODUCT_NAME} updates so teammates’ messages and work updates reach me.`;
const DEFAULT_EVENTS: WebhookEvent[] = WEBHOOK_EVENT_KINDS.map(kind => kind.value);
const LABEL_MAX = 80;

const EVENT_SHORT_LABELS: Record<string, string> = {
  'thread.updated': 'Threads',
  'discovery.updated': 'Discovery',
  'decision.requested': 'Decisions',
  'message.updated': 'Messages',
};

function formatEventsSummary(events?: WebhookEvent[]) {
  if (!events?.length) return '';
  const labels = events.map(item => EVENT_SHORT_LABELS[item]).filter(Boolean);
  return [...new Set(labels)].join(' · ');
}

function formatDeliveryTime(at?: string | null) {
  if (!at) return '';
  try {
    return new Date(at).toLocaleString(undefined, {
      year: 'numeric',
      month: 'numeric',
      day: 'numeric',
      hour: 'numeric',
      minute: '2-digit',
    });
  } catch {
    return at;
  }
}

function targetsUpdatesSection() {
  if (typeof window === 'undefined') return false;
  const query = window.location.hash.split('?')[1] ?? '';
  return new URLSearchParams(query).get('section') === 'updates';
}

type RowFeedback = {
  ok: boolean;
  badge: string;
  text: string;
};

type EditingRow = {
  connectionId: string;
  webhook: AgentWebhookData | null;
  standalone: boolean;
  label: string;
};

/** Personal webhook & notification destinations, their delivery state, and per-webhook management. */
export function AgentUpdates({
  orgId,
  hasConnectedAgent = false,
  levels,
  change,
  onChanged,
}: {
  orgId: string;
  hasConnectedAgent?: boolean;
  levels?: NotificationLevelInfo[];
  change?: { orgId: string; state?: UpdatesState };
  onChanged?: () => void;
}) {
  const [state, setState] = useState<UpdatesState | null>(null);
  const [busy, setBusy] = useState(false);
  const [testingId, setTestingId] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState('');
  const [adding, setAdding] = useState(false);
  const [newLabel, setNewLabel] = useState('');
  const [newUrl, setNewUrl] = useState('');
  const [newAuth, setNewAuth] = useState('');
  const [newEvents, setNewEvents] = useState<WebhookEvent[]>(DEFAULT_EVENTS);
  const [addError, setAddError] = useState('');
  const [editing, setEditing] = useState<EditingRow | null>(null);
  const [removingId, setRemovingId] = useState<string | null>(null);
  const [rowFeedback, setRowFeedback] = useState<Record<string, RowFeedback>>({});
  const [outcome, setOutcome] = useState<{ ok: boolean; text: string } | null>(null);
  const headingId = useId();
  const addErrorId = useId();
  const sectionRef = useRef<HTMLDivElement>(null);
  const scrollToUpdates = useRef(targetsUpdatesSection());
  const generation = useRef(0);
  const shown = useRef(false);
  const shownOrg = useRef(orgId);
  shown.current = state !== null;
  const mounted = useRef(false);

  useEffect(() => {
    mounted.current = true;
    const current = ++generation.current;
    const controller = new AbortController();
    setOutcome(null); setBusy(false); setError('');
    const hasState = shownOrg.current === orgId && shown.current;
    if (shownOrg.current !== orgId) {
      setState(null);
      setAdding(false);
      setEditing(null);
      setRemovingId(null);
      setRowFeedback({});
      shownOrg.current = orgId;
    }
    if (change?.orgId === orgId && change.state) { setState(change.state); toast.dismiss('agents:updates-reload'); }
    else {
      loadUpdates(orgId, controller.signal).then(next => {
        if (mounted.current && !controller.signal.aborted && current === generation.current) { setState(next); toast.dismiss('agents:updates-reload'); }
      }).catch(failure => {
        if (!mounted.current || controller.signal.aborted || current !== generation.current) return;
        const outcome = failedReadOutcome(failure, { shown: hasState, started: change?.orgId === orgId });
        if (outcome === 'toast') reloadWarning('notification status', 'agents:updates-reload', failure);
        else if (outcome !== 'silent') { setState(null); setError(userMessage(failure)); }
      });
    }
    return () => { mounted.current = false; controller.abort(); };
  }, [orgId, change]);

  useEffect(() => {
    if (!state || (!scrollToUpdates.current && !targetsUpdatesSection())) return;
    scrollToUpdates.current = false;
    sectionRef.current?.scrollIntoView({ behavior: 'smooth', block: 'center' });
  }, [state]);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1800);
    return () => window.clearTimeout(timer);
  }, [copied]);

  async function refresh() {
    const current = generation.current;
    const next = await loadUpdates(orgId);
    if (mounted.current && current === generation.current) setState(next);
  }

  async function copyPrompt() {
    const result = await runAction(() => navigator.clipboard.writeText(UPDATES_PROMPT), {
      toastId: 'agents:copy-updates-prompt',
      describe: () => `${PRODUCT_NAME} cannot copy the prompt. Select it and copy it.`,
    });
    if (result === 'ok') setCopied(true);
  }

  function resetAddForm() {
    setAdding(false);
    setNewLabel('');
    setNewUrl('');
    setNewAuth('');
    setNewEvents(DEFAULT_EVENTS);
    setAddError('');
  }

  async function submitAdd(event: React.FormEvent) {
    event.preventDefault();
    if (busy || !newUrl.trim()) return;
    setBusy(true);
    setAddError('');
    try {
      await runAction(async () => {
        const created = await createStandaloneWebhook(orgId, {
          label: newLabel.trim() || 'Webhook',
          url: newUrl.trim(),
          authorization: newAuth.trim() || undefined,
          events: newEvents,
        });
        if (!mounted.current) return;
        resetAddForm();
        setRowFeedback(current => ({
          ...current,
          [created.connectionId]: {
            ok: true,
            badge: 'Connected · Test delivered',
            text: `Test delivered to ${created.host}.`,
          },
        }));
        await refresh();
        onChanged?.();
      }, { onFormError: setAddError });
    } finally {
      if (mounted.current) setBusy(false);
    }
  }

  async function openEdit(destination: UpdatesDestination) {
    const connectionId = destination.connectionId;
    if (!connectionId || busy) return;
    if (editing?.connectionId === connectionId) {
      setEditing(null);
      return;
    }
    setRemovingId(null);
    setAdding(false);
    setBusy(true);
    try {
      const data = await loadAgentWebhook(connectionId);
      if (!mounted.current) return;
      setEditing({
        connectionId,
        webhook: data.webhook,
        standalone: data.standalone ?? Boolean(destination.standalone),
        label: data.label ?? destination.label ?? 'Webhook',
      });
    } catch (failure) {
      if (mounted.current) toast.error(userMessage(failure), { id: 'agents:open-webhook' });
    } finally {
      if (mounted.current) setBusy(false);
    }
  }

  async function testSingleWebhook(destination: UpdatesDestination) {
    const connectionId = destination.connectionId;
    if (!connectionId || busy || testingId) return;
    setTestingId(connectionId);
    try {
      const result = await testAgentWebhook(connectionId);
      if (!mounted.current) return;
      setRowFeedback(current => ({
        ...current,
        [connectionId]: result.delivered
          ? {
              ok: true,
              badge: 'Connected · Test delivered',
              text: `Test delivered to ${result.host}.`,
            }
          : {
              ok: false,
              badge: 'Test failed',
              text: result.error || `The webhook at ${result.host} did not accept the test event.`,
            },
      }));
      await refresh();
    } catch (failure) {
      if (mounted.current) {
        setRowFeedback(current => ({
          ...current,
          [connectionId]: {
            ok: false,
            badge: 'Test failed',
            text: userMessage(failure),
          },
        }));
      }
    } finally {
      if (mounted.current) setTestingId(null);
    }
  }

  async function removeWebhook(connectionId: string) {
    if (busy) return;
    setBusy(true);
    try {
      await runAction(async () => {
        await removeAgentWebhook(connectionId);
        if (!mounted.current) return;
        setRemovingId(null);
        setEditing(current => current?.connectionId === connectionId ? null : current);
        setRowFeedback(current => {
          const next = { ...current };
          delete next[connectionId];
          return next;
        });
        await refresh();
        onChanged?.();
      }, { toastId: 'agent-webhook:remove' });
    } finally {
      if (mounted.current) setBusy(false);
    }
  }

  async function changeProfile(connectionId: string, nextProfile: NotificationProfile) {
    if (busy) return;
    setBusy(true);
    try {
      await runAction(async () => {
        const next = await saveNotificationProfile(orgId, connectionId, nextProfile);
        if (mounted.current) setState(next);
        onChanged?.();
      }, { toastId: 'agents:notification-profile' });
    } finally {
      if (mounted.current) setBusy(false);
    }
  }

  async function testAll() {
    const current = generation.current;
    setBusy(true); setOutcome(null);
    try {
      const result = await sendUpdatesTest(orgId);
      if (!mounted.current || current !== generation.current) return;
      setOutcome(testOutcome(result));
      const next = await loadUpdates(orgId);
      if (mounted.current && current === generation.current) setState(next);
    } catch (failure) {
      if (mounted.current && current === generation.current) setOutcome({ ok: false, text: userMessage(failure) });
    } finally { if (mounted.current && current === generation.current) setBusy(false); }
  }

  if (!state) return error ? <p role="alert" className="text-sm text-destructive">{error}</p> : null;

  const destinations = dedupeDestinations(state.destinations);
  const webhooks = destinations.filter(destination => destination.kind === 'webhook');
  const otherDestinations = destinations.filter(destination => destination.kind !== 'webhook');
  const last = updatesLast(state);
  const needsSetup = !state.declined && !destinations.length && !adding;

  const toggleNewEvent = (value: WebhookEvent) =>
    setNewEvents(chosen => chosen.includes(value) ? chosen.filter(item => item !== value) : [...chosen, value]);

  return (
    <section
      ref={sectionRef}
      id="agent-updates"
      aria-labelledby={headingId}
      className="grid grid-cols-1 gap-4 rounded-xl border border-border bg-surface-panel p-4 text-sm"
      data-testid="webhooks-notifications-card"
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex items-center gap-2">
            <Bell size={16} aria-hidden="true" className="shrink-0 text-muted-foreground" />
            <h3 id={headingId} className="m-0 text-sm font-medium text-foreground">
              Webhooks &amp; notifications
            </h3>
          </div>
          <p className="m-0 text-xs text-muted-foreground">
            {updatesSummary(state)}{last ? ` · ${last}` : ''}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {otherDestinations.some(destination => destination.kind === 'slack' && !destination.pending) && testable(state) && (
            <Button type="button" variant="secondary" size="sm" disabled={busy || Boolean(testingId)} onClick={() => void testAll()}>
              {busy ? 'Sending…' : 'Send test'}
            </Button>
          )}
          <Button
            type="button"
            variant={adding ? 'ghost' : 'secondary'}
            size="sm"
            disabled={busy}
            aria-expanded={adding}
            data-testid="add-webhook-button"
            onClick={() => {
              if (adding) {
                resetAddForm();
              } else {
                setEditing(null);
                setRemovingId(null);
                setAddError('');
                setAdding(true);
              }
            }}
          >
            {adding ? 'Cancel' : <><Plus size={14} aria-hidden="true" />Add webhook</>}
          </Button>
        </div>
      </div>

      {adding && (
        <form
          aria-label="Add webhook"
          aria-describedby={addError ? addErrorId : undefined}
          className={`${formClass} rounded-lg border border-border bg-muted/25 p-3.5`}
          data-testid="add-webhook-form"
          onSubmit={event => void submitAdd(event)}
        >
          <Field label="Name">
            <Input
              autoFocus
              value={newLabel}
              maxLength={LABEL_MAX}
              placeholder="e.g. Orca, Claude Code, Cursor"
              autoComplete="off"
              disabled={busy}
              onChange={event => setNewLabel(event.target.value)}
            />
          </Field>
          <Field label="Webhook URL">
            <Input
              type="url"
              required
              value={newUrl}
              placeholder="https://"
              autoComplete="off"
              disabled={busy}
              onChange={event => setNewUrl(event.target.value)}
            />
          </Field>
          <Field label="Authorization header (optional)">
            <Input
              type="password"
              value={newAuth}
              placeholder="Bearer …"
              autoComplete="off"
              disabled={busy}
              onChange={event => setNewAuth(event.target.value)}
            />
          </Field>
          <SettingsRow
            label="Events"
            control={
              <fieldset aria-label="Events" className="m-0 grid min-w-0 gap-2 border-0 p-0">
                {WEBHOOK_EVENT_KINDS.map(kind => (
                  <label key={kind.value} className="flex items-center gap-2">
                    <Checkbox
                      checked={newEvents.includes(kind.value)}
                      disabled={busy}
                      onCheckedChange={() => toggleNewEvent(kind.value)}
                    />
                    {kind.label}
                  </label>
                ))}
                <p className="text-muted-foreground">Messages from teammates always go to this webhook.</p>
              </fieldset>
            }
          />
          {addError && <p id={addErrorId} role="alert" className="text-destructive">{addError}</p>}
          <SettingsActions>
            <Button size="sm" type="button" variant="ghost" disabled={busy} onClick={resetAddForm}>Cancel</Button>
            <Button size="sm" type="submit" disabled={busy || !newUrl.trim()} data-testid="save-test-webhook-button">
              {busy ? 'Testing…' : 'Save & test'}
            </Button>
          </SettingsActions>
        </form>
      )}

      {webhooks.length > 0 && (
        <DividedList card>
          {webhooks.map((destination, index) => {
            const connectionId = destination.connectionId;
            const key = connectionId ?? `${destination.host ?? 'webhook'}-${index}`;
            const feedback = connectionId ? rowFeedback[connectionId] : undefined;
            const isEditing = Boolean(connectionId && editing?.connectionId === connectionId);
            const isRemoving = Boolean(connectionId && removingId === connectionId);
            const isTesting = Boolean(connectionId && testingId === connectionId);
            const eventsSummary = formatEventsSummary(destination.events);
            const deliveredTime = formatDeliveryTime(destination.lastDeliveryAt);

            const statusBadge = feedback ? (
              feedback.ok ? (
                <span
                  className="inline-flex items-center gap-1 rounded-full bg-emerald-500/12 px-2 py-0.5 text-xs font-medium text-emerald-700 dark:text-emerald-400"
                  data-testid="webhook-status-badge"
                >
                  <CheckCircle2 size={12} aria-hidden="true" />
                  {feedback.badge}
                </span>
              ) : (
                <span
                  className="inline-flex items-center gap-1 rounded-full bg-destructive/12 px-2 py-0.5 text-xs font-medium text-destructive"
                  data-testid="webhook-status-badge"
                >
                  <AlertCircle size={12} aria-hidden="true" />
                  {feedback.badge}
                </span>
              )
            ) : destination.failing ? (
              <span
                className="inline-flex items-center gap-1 rounded-full bg-destructive/12 px-2 py-0.5 text-xs font-medium text-destructive"
                data-testid="webhook-status-badge"
              >
                <AlertCircle size={12} aria-hidden="true" />
                Delivery failed
              </span>
            ) : (
              <span
                className="inline-flex items-center gap-1 rounded-full bg-emerald-500/12 px-2 py-0.5 text-xs font-medium text-emerald-700 dark:text-emerald-400"
                data-testid="webhook-status-badge"
              >
                <CheckCircle2 size={12} aria-hidden="true" />
                Connected
              </span>
            );

            return (
              <DetailRow
                key={key}
                icon={<WebhookIcon size={16} />}
                title={
                  <span className="flex flex-wrap items-center gap-2">
                    <span className="truncate font-medium text-foreground">
                      {destination.label || destination.host || 'Webhook'}
                    </span>
                    {destination.host && (
                      <code className="rounded bg-muted px-1.5 py-0.5 font-mono text-xs text-muted-foreground">
                        {destination.host}
                      </code>
                    )}
                    {statusBadge}
                  </span>
                }
                meta={
                  <span className="grid gap-0.5">
                    {feedback && (
                      <span
                        role="status"
                        className={feedback.ok ? 'text-emerald-700 dark:text-emerald-400' : 'text-destructive'}
                        data-testid="webhook-row-feedback"
                      >
                        {feedback.text}
                      </span>
                    )}
                    {!feedback && destination.lastDeliveryError && (
                      <span className="text-destructive">
                        Last delivery failed: {destination.lastDeliveryError}
                      </span>
                    )}
                    <span>
                      {[
                        eventsSummary,
                        deliveredTime ? `Last delivered ${deliveredTime}` : 'No events delivered yet',
                      ].filter(Boolean).join(' · ')}
                    </span>
                  </span>
                }
                actions={
                  connectionId ? (
                    <>
                      <NotificationLevel
                        id={`webhook-notifications-${connectionId}`}
                        levels={levels}
                        value={destination.profile ?? 'all'}
                        disabled={busy || isTesting}
                        onChange={next => void changeProfile(connectionId, next)}
                      />
                      <Button
                        type="button"
                        variant="secondary"
                        size="sm"
                        disabled={busy || isTesting}
                        aria-expanded={isEditing}
                        onClick={() => void openEdit(destination)}
                      >
                        Edit
                      </Button>
                      <Button
                        type="button"
                        variant="secondary"
                        size="sm"
                        disabled={busy || Boolean(testingId)}
                        onClick={() => void testSingleWebhook(destination)}
                      >
                        {isTesting ? 'Testing…' : 'Test'}
                      </Button>
                      <Button
                        type="button"
                        variant="ghost"
                        size="sm"
                        className="text-muted-foreground hover:text-destructive"
                        disabled={busy || isTesting}
                        aria-expanded={isRemoving}
                        onClick={() => {
                          setEditing(null);
                          setAdding(false);
                          setRemovingId(current => current === connectionId ? null : connectionId);
                        }}
                      >
                        Remove
                      </Button>
                    </>
                  ) : undefined
                }
                panel={
                  isEditing && editing ? (
                    <section aria-label={`Edit ${editing.label}`} className="grid gap-3 text-sm">
                      <AgentWebhook
                        connectionId={editing.connectionId}
                        initial={editing.webhook}
                        standalone={editing.standalone}
                        initialLabel={editing.label}
                        onClose={() => setEditing(null)}
                        onSaved={({ webhook: saved, tested }) => {
                          setRowFeedback(current => ({
                            ...current,
                            [editing.connectionId]: {
                              ok: true,
                              badge: tested ? 'Connected · Test delivered' : 'Connected · Saved',
                              text: tested
                                ? `Test delivered to ${saved?.host ?? destination.host ?? 'webhook'}.`
                                : 'Webhook settings saved.',
                            },
                          }));
                        }}
                        onChanged={() => {
                          void refresh();
                          onChanged?.();
                        }}
                      />
                    </section>
                  ) : isRemoving && connectionId ? (
                    <ConfirmInline
                      label={`Remove ${destination.label || destination.host || 'webhook'}`}
                      message={`Remove ${destination.label || destination.host || 'this webhook'}? ${PRODUCT_NAME} stops sending events to ${destination.host || 'this destination'}. You cannot undo this.`}
                      confirmLabel="Remove webhook"
                      busy={busy}
                      onConfirm={() => void removeWebhook(connectionId)}
                      onCancel={() => setRemovingId(null)}
                    />
                  ) : undefined
                }
              />
            );
          })}
        </DividedList>
      )}

      {otherDestinations.length > 0 && (
        <DividedList card>
          {otherDestinations.map((destination, index) => (
            <DetailRow
              key={destination.connectionId ?? `${destination.kind}-${index}`}
              icon={<Bell size={16} />}
              title={
                destination.kind === 'slack'
                  ? 'Slack direct messages'
                  : (destination.label || 'Connected agent')
              }
              meta={
                destination.kind === 'slack' && destination.pending === 'link'
                  ? `In Slack, send /hamster updates to the ${PRODUCT_NAME} app to link your account.`
                  : destination.kind === 'slack' && destination.pending === 'starting'
                    ? 'Slack direct messages are starting. Refresh to check their status.'
                    : destination.failing
                      ? 'The last delivery failed.'
                      : destination.lastDeliveryAt
                        ? `Last delivered ${formatDeliveryTime(destination.lastDeliveryAt)}.`
                        : 'Nothing delivered yet.'
              }
            />
          ))}
        </DividedList>
      )}

      {outcome && (
        <StatusRegion className={outcome.ok ? 'text-muted-foreground' : 'text-destructive'}>
          {outcome.text}
        </StatusRegion>
      )}

      {needsSetup && (
        <div className="grid gap-3 text-sm" data-testid="updates-setup-guide">
          <p className="leading-relaxed text-muted-foreground">
            Add a webhook above for any receiver (Orca, Claude routines, Cursor, or custom automations), or let your agent set up updates for you.
          </p>
          <p className="text-xs leading-relaxed text-muted-foreground">
            {hasConnectedAgent
              ? 'Or paste this into your agent to choose a destination and run a test:'
              : 'Connect your agent above — or paste this into your agent anytime:'}
          </p>
          <div className="flex items-start justify-between gap-2 rounded-lg border border-border bg-muted/40 px-3 py-2.5">
            <p className="min-w-0 flex-1 select-all font-mono text-xs leading-relaxed text-foreground break-words" data-testid="updates-prompt-text">
              {UPDATES_PROMPT}
            </p>
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              className="shrink-0 text-muted-foreground hover:text-foreground"
              aria-label={copied ? 'Updates prompt copied' : 'Copy updates prompt'}
              title={copied ? 'Copied' : 'Copy prompt'}
              onClick={() => void copyPrompt()}
            >
              {copied ? (
                <Check size={15} aria-hidden="true" className="text-emerald-600 dark:text-emerald-400" />
              ) : (
                <Copy size={15} aria-hidden="true" />
              )}
            </Button>
          </div>
        </div>
      )}
    </section>
  );
}
