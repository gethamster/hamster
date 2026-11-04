import { useEffect, useState } from 'react';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { Field } from './admin/AdminControls';
import { deliveryStatus, testAccepted } from './webhook-status.mjs';
import { loadAgentWebhook, removeAgentWebhook, saveAgentWebhook, type AgentWebhook as Webhook, type WebhookEvent } from './agent-connections';

const kinds: { value: WebhookEvent; label: string }[] = [
  { value: 'thread.updated', label: 'Delivery threads: questions, progress, results' },
  { value: 'discovery.updated', label: 'Discovery asks: input needed, progress, answers' },
];

/** One connection's event webhook, for clients that receive webhooks but never subscribe themselves (a Grok routine). */
export function AgentWebhook({ connectionId, onClose }: { connectionId: string; onClose: () => void }) {
  const [current, setCurrent] = useState<Webhook | null | undefined>(undefined);
  const [url, setUrl] = useState('');
  const [authorization, setAuthorization] = useState('');
  const [events, setEvents] = useState<WebhookEvent[]>(kinds.map(kind => kind.value));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState('');

  useEffect(() => {
    const controller = new AbortController();
    loadAgentWebhook(connectionId, controller.signal)
      .then(result => { setCurrent(result.webhook); if (result.webhook) setEvents(result.webhook.events); })
      .catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => controller.abort();
  }, [connectionId]);

  async function act(operation: () => Promise<void>) {
    setBusy(true); setError(''); setSaved('');
    try { await operation(); } catch (failure) { setError((failure as Error).message); } finally { setBusy(false); }
  }
  const toggle = (value: WebhookEvent) => setEvents(chosen => chosen.includes(value) ? chosen.filter(item => item !== value) : [...chosen, value]);

  return <form role="group" aria-label="Event webhook" className="grid gap-3 text-sm" onSubmit={event => {
    event.preventDefault();
    void act(async () => { const next = (await saveAgentWebhook(connectionId, url.trim(), authorization.trim(), events)).webhook; setCurrent(next); if (next) setSaved(testAccepted(next)); setUrl(''); setAuthorization(''); });
  }}>
    <p className="text-muted-foreground">Studio posts here when work needs this person or makes progress, for agents that can't subscribe themselves, such as a Grok routine. It sends a test event first.</p>
    {current === undefined && !error && <p role="status" className="text-muted-foreground">Loading webhook…</p>}
    {current && <p role="status">Sending {current.events.join(' and ')} to <code>{current.host}</code>{current.authorization ? ' with an Authorization header' : ''}.</p>}
    {saved && <p role="status">{saved}</p>}
    {!saved && current && (() => { const status = deliveryStatus(current); return status && <p role={status.ok ? 'status' : 'alert'} className={status.ok ? 'text-muted-foreground' : 'text-destructive'}>{status.text}</p>; })()}
    <div className="w-96 max-w-full"><Field label={current ? 'New webhook URL' : 'Webhook URL'}><Input type="url" required value={url} placeholder="https://" autoComplete="off" disabled={busy} onChange={event => setUrl(event.target.value)} /></Field></div>
    <div className="w-96 max-w-full"><Field label="Authorization header (optional)"><Input type="password" value={authorization} placeholder="Bearer …" autoComplete="off" disabled={busy} onChange={event => setAuthorization(event.target.value)} /></Field></div>
    <fieldset className="grid gap-1.5"><legend className="mb-1.5">Events</legend>
      {kinds.map(kind => <label key={kind.value} className="flex items-center gap-2"><input type="checkbox" checked={events.includes(kind.value)} disabled={busy} onChange={() => toggle(kind.value)} />{kind.label}</label>)}
    </fieldset>
    {error && <p role="alert" className="text-destructive">{error}</p>}
    <div className="flex flex-wrap gap-2">
      <Button size="sm" type="submit" disabled={busy || !url.trim() || !events.length}>{busy ? 'Testing…' : 'Test and save'}</Button>
      {current && <Button size="sm" type="button" variant="destructive" disabled={busy} onClick={() => void act(async () => { await removeAgentWebhook(connectionId); setCurrent(null); })}>Remove webhook</Button>}
      <Button size="sm" type="button" variant="ghost" disabled={busy} onClick={onClose}>Close</Button>
    </div>
  </form>;
}
