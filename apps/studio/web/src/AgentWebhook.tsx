import { useId, useState } from 'react';
import { Checkbox } from './components/ui/checkbox';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { Field, formClass } from './admin/AdminControls';
import { SettingsRow, SettingsActions } from './components/SettingsSection';
import { ConfirmInline } from './components/ConfirmInline';
import { StatusRegion } from './components/StatusRegion';
import { deliveryStatus } from './webhook-status.mjs';
import { removeAgentWebhook, saveAgentWebhook, type AgentWebhook as Webhook, type WebhookEvent } from './agent-connections';
import { runAction } from './run-action';
import { PRODUCT_NAME } from './product-name.mjs';

const kinds: { value: WebhookEvent; label: string }[] = [
  { value: 'thread.updated', label: 'Threads: questions, progress, results' },
  { value: 'discovery.updated', label: 'Discovery asks: input needed, progress, answers' },
  { value: 'decision.requested', label: 'Decisions: proposals to accept or reject' },
];

/**
 * One connection's event webhook, for clients that receive webhooks but never subscribe themselves (a Grok routine).
 * `initial` is the saved webhook, loaded before the panel opens so the panel does not grow after it appears.
 */
export function AgentWebhook({ connectionId, initial, onClose, onChanged }: { connectionId: string; initial: Webhook | null; onClose: () => void; onChanged?: () => void }) {
  const [current, setCurrent] = useState<Webhook | null>(initial);
  const [url, setUrl] = useState('');
  const [authorization, setAuthorization] = useState('');
  const [events, setEvents] = useState<WebhookEvent[]>(initial?.events ?? kinds.map(kind => kind.value));
  const [busy, setBusy] = useState(false);
  const errorId = useId();
  const [error, setError] = useState('');
  const [removing, setRemoving] = useState(false);

  async function act(operation: () => Promise<void>, toastId?: string) {
    setBusy(true); setError('');
    try { await runAction(operation, { toastId, onFormError: setError }); }
    finally { setBusy(false); }
  }
  const toggle = (value: WebhookEvent) => setEvents(chosen => chosen.includes(value) ? chosen.filter(item => item !== value) : [...chosen, value]);
  const delivery = current ? deliveryStatus(current) : null;
  const status = delivery?.ok ? delivery.text : '';

  return <form role="group" aria-label="Event webhook" aria-describedby={error ? errorId : undefined} className={formClass} onSubmit={event => {
    event.preventDefault();
    void act(async () => { setCurrent((await saveAgentWebhook(connectionId, url.trim(), authorization.trim(), events)).webhook); setUrl(''); setAuthorization(''); onChanged?.(); });
  }}>
    <p className="text-muted-foreground">For agents that cannot subscribe to events, such as a Grok routine.</p>
    {current && <p role="status">Sending to <code>{current.host}</code>{current.authorization ? ' with an Authorization header' : ''}.</p>}
    <StatusRegion className={!status ? 'sr-only' : 'text-muted-foreground'}>{status}</StatusRegion>
    {delivery && !delivery.ok && <p role="alert" className="text-destructive">{delivery.text}</p>}
    <Field label={current ? 'New webhook URL' : 'Webhook URL'}><Input type="url" required autoFocus value={url} placeholder="https://" autoComplete="off" disabled={busy} onChange={event => setUrl(event.target.value)} /></Field>
    <Field label="Authorization header (optional)"><Input type="password" value={authorization} placeholder="Bearer …" autoComplete="off" disabled={busy} onChange={event => setAuthorization(event.target.value)} /></Field>
    <SettingsRow label="Events" control={<fieldset aria-label="Events" className="m-0 grid min-w-0 gap-2 border-0 p-0">
      {kinds.map(kind => <label key={kind.value} className="flex items-center gap-2"><Checkbox checked={events.includes(kind.value)} disabled={busy} onCheckedChange={() => toggle(kind.value)} />{kind.label}</label>)}
      <p className="text-muted-foreground">Messages from teammates always go to this webhook.</p>
    </fieldset>} />
    {error && <p id={errorId} role="alert" className="text-destructive">{error}</p>}
    <SettingsActions>
      <Button size="sm" type="button" variant="ghost" disabled={busy} onClick={onClose}>Close</Button>
      {current && <Button size="sm" type="button" variant="destructive" disabled={busy} aria-expanded={removing} onClick={() => setRemoving(!removing)}>Remove webhook</Button>}
      <Button size="sm" type="submit" disabled={busy || !url.trim()}>{busy ? 'Testing…' : 'Test and save'}</Button>
    </SettingsActions>
    {current && removing && <ConfirmInline label="Remove webhook" message={`Remove the webhook to ${current.host}? ${PRODUCT_NAME} stops sending events there. You cannot undo this.`} confirmLabel="Remove webhook" busy={busy}
      onConfirm={() => void act(async () => { await removeAgentWebhook(connectionId); setCurrent(null); setRemoving(false); onChanged?.(); }, 'agent-webhook:remove')} onCancel={() => setRemoving(false)} />}
  </form>;
}
