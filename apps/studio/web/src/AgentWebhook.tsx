import { useState } from 'react';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { Field, formClass } from './admin/AdminControls';
import { SettingsRow } from './components/SettingsSection';
import { ConfirmInline } from './components/ConfirmInline';
import { StatusRegion } from './components/StatusRegion';
import { deliveryStatus } from './webhook-status.mjs';
import { removeAgentWebhook, saveAgentWebhook, type AgentWebhook as Webhook, type WebhookEvent } from './agent-connections';
import { userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';

const kinds: { value: WebhookEvent; label: string }[] = [
  { value: 'thread.updated', label: 'Delivery threads: questions, progress, results' },
  { value: 'discovery.updated', label: 'Discovery asks: input needed, progress, answers' },
  { value: 'decision.requested', label: 'Decisions: a proposal waiting for you to accept or reject' },
];

/**
 * One connection's event webhook, for clients that receive webhooks but never subscribe themselves (a Grok routine).
 * `initial` is the saved webhook, loaded before the panel opens so the panel does not grow after it appears.
 */
export function AgentWebhook({ connectionId, initial, onClose }: { connectionId: string; initial: Webhook | null; onClose: () => void }) {
  const [current, setCurrent] = useState<Webhook | null>(initial);
  const [url, setUrl] = useState('');
  const [authorization, setAuthorization] = useState('');
  const [events, setEvents] = useState<WebhookEvent[]>(initial?.events ?? kinds.map(kind => kind.value));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [removing, setRemoving] = useState(false);

  /** As in AgentConnections: a button's failure toasts under its own `toastId`, which its success dismisses; without one it fails at the form. */
  async function act(operation: () => Promise<void>, toastId?: string) {
    setBusy(true); setError('');
    try { await operation(); if (toastId) toast.dismiss(toastId); }
    catch (failure) { if (toastId) toast.error(userMessage(failure), { id: toastId }); else setError(userMessage(failure)); }
    finally { setBusy(false); }
  }
  const toggle = (value: WebhookEvent) => setEvents(chosen => chosen.includes(value) ? chosen.filter(item => item !== value) : [...chosen, value]);
  const delivery = current ? deliveryStatus(current) : null;
  const status = delivery?.ok ? delivery.text : '';

  return <form role="group" aria-label="Event webhook" className={formClass} onSubmit={event => {
    event.preventDefault();
    void act(async () => { setCurrent((await saveAgentWebhook(connectionId, url.trim(), authorization.trim(), events)).webhook); setUrl(''); setAuthorization(''); });
  }}>
    <p className="text-muted-foreground">Studio sends an event here when work needs you or makes progress. Use this for agents that cannot subscribe, such as a Grok routine.</p>
    {current && <p role="status">Sending {current.events.join(', ')} to <code>{current.host}</code>{current.authorization ? ' with an Authorization header' : ''}.</p>}
    <StatusRegion className={!status ? 'sr-only' : 'text-muted-foreground'}>{status}</StatusRegion>
    {delivery && !delivery.ok && <p role="alert" className="text-destructive">{delivery.text}</p>}
    <Field label={current ? 'New webhook URL' : 'Webhook URL'}><Input type="url" required autoFocus value={url} placeholder="https://" autoComplete="off" disabled={busy} onChange={event => setUrl(event.target.value)} /></Field>
    <Field label="Authorization header (optional)"><Input type="password" value={authorization} placeholder="Bearer …" autoComplete="off" disabled={busy} onChange={event => setAuthorization(event.target.value)} /></Field>
    <SettingsRow label="Events" control={<fieldset aria-label="Events" className="grid gap-1.5">
      {kinds.map(kind => <label key={kind.value} className="flex items-center gap-2"><input type="checkbox" checked={events.includes(kind.value)} disabled={busy} onChange={() => toggle(kind.value)} />{kind.label}</label>)}
      <p className="text-muted-foreground">Messages from teammates always go to this webhook.</p>
    </fieldset>} />
    {error && <p role="alert" className="text-destructive">{error}</p>}
    <div className="settings-form-actions">
      <Button size="sm" type="submit" disabled={busy || !url.trim()}>{busy ? 'Testing…' : 'Test and save'}</Button>
      {current && <Button size="sm" type="button" variant="destructive" disabled={busy} aria-expanded={removing} onClick={() => setRemoving(!removing)}>Remove webhook</Button>}
      <Button size="sm" type="button" variant="ghost" disabled={busy} onClick={onClose}>Close</Button>
    </div>
    {current && removing && <ConfirmInline label="Remove webhook" message={`Remove the webhook to ${current.host}? Studio stops sending events there. You cannot undo this.`} confirmLabel="Remove webhook" busy={busy}
      onConfirm={() => void act(async () => { await removeAgentWebhook(connectionId); setCurrent(null); setRemoving(false); }, 'agent-webhook:remove')} onCancel={() => setRemoving(false)} />}
  </form>;
}
