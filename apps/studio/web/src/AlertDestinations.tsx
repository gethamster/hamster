import { SettingsActions } from './components/SettingsSection';
import { useRef, useState } from 'react';
import { Choice, Field, formClass } from './admin/AdminControls';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelAddAction } from './components/PanelAddAction';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { runAction } from './run-action';
import { saveDestination, removeDestination, testDestination, type AlertDestination, type AlertRule, type DestinationInput } from './alert-settings';

export function AlertDestinations({ destinations, alerts, onEditAlert, onChanged }: {
  destinations: AlertDestination[]; alerts: AlertRule[]; onEditAlert: (rule: AlertRule) => void; onChanged: () => Promise<void>;
}) {
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<AlertDestination | null>(null);
  const [tested, setTested] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const active = useRef(false);

  async function act(work: () => Promise<void>, form = false) {
    if (active.current) return;
    active.current = true; setBusy(true); setError(''); setTested(null);
    try {
      await runAction(work, {
        ...(form ? { onFormError: setError } : { toastId: 'alert-destinations:action' }),
        onUncertain: setError,
      });
    } finally { active.current = false; setBusy(false); }
  }
  return <section className="grid gap-3" aria-label="API destinations" aria-busy={busy}>
    <PanelAddAction label="Add API destination" open={adding || !!editing} disabled={busy} onToggle={() => { setAdding(!adding && !editing); setEditing(null); setError(''); setDeleting(null); }} />
    {(adding || editing) && <DestinationForm key={editing?.id ?? 'new'} initial={editing} busy={busy} error={error} onSave={(input, id) => void act(async () => {
      await saveDestination(input, id, !!editing); setAdding(false); setEditing(null); await onChanged();
    }, true)} />}
    {!adding && !editing && error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {destinations.length > 0 && <DividedList card>{destinations.map(destination => {
      const assigned = alerts.filter(rule => rule.destinationId === destination.id);
      return <DetailRow key={destination.id} icon={null}
        title={destination.name} meta={`${destination.host}${destination.authConfigured ? ' · Authentication configured' : ''}`}
        actions={<><Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => void act(async () => {
          await testDestination(destination.id); setTested(destination.id);
        })}>Test</Button><Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => { setEditing(destination); setAdding(false); setError(''); }}>Replace</Button><Button type="button" variant="ghost" size="sm" disabled={busy} aria-expanded={deleting === destination.id}
          onClick={() => { setDeleting(deleting === destination.id ? null : destination.id); setError(''); }}>Remove</Button></>}
        panel={deleting === destination.id && <ConfirmInline label={`Remove ${destination.name}`} message={`Remove ${destination.name}? Alerts using this destination must be changed first.`}
          confirmLabel="Remove" busy={busy} onCancel={() => setDeleting(null)} onConfirm={() => void act(async () => {
            await removeDestination(destination.id); setDeleting(null); await onChanged();
          })} />} >
        <div className="grid gap-2 text-sm">
          {assigned.length > 0 ? <>
            <p className="text-muted-foreground">Receives firing and recovery notifications for</p>
            <ul className="grid gap-1" aria-label={`Alerts sent to ${destination.name}`}>
              {assigned.map(rule => <li key={rule.id} className="flex flex-wrap items-center gap-x-2">
                <Button type="button" size="sm" variant="link" className="h-auto justify-start whitespace-normal p-0 text-left"
                  disabled={busy} aria-label={`Edit alert ${rule.name}`} onClick={() => onEditAlert(rule)}>{rule.name}</Button>
                {!rule.enabled && <span className="text-muted-foreground">Paused</span>}
              </li>)}
            </ul>
          </> : <p className="text-muted-foreground">No alerts send here. Choose this destination in an alert’s Send to field.</p>}
          {tested === destination.id && <p role="status">Test notification accepted.</p>}
        </div>
      </DetailRow>;
    })}</DividedList>}
  </section>;
}

function DestinationForm({ initial, busy, error, onSave }: { initial: AlertDestination | null; busy: boolean; error: string; onSave: (input: DestinationInput, operationId: string) => void }) {
  const [name, setName] = useState(initial?.name ?? '');
  const [url, setUrl] = useState('');
  const [authentication, setAuthentication] = useState('bearer');
  const [header, setHeader] = useState('X-API-Key');
  const [key, setKey] = useState('');
  const [template, setTemplate] = useState('');
  const [extraHeaders, setExtraHeaders] = useState('');
  const [signingSecret, setSigningSecret] = useState('');
  const [invalid, setInvalid] = useState('');
  const operation = useRef(initial?.id ?? crypto.randomUUID());
  function changed() { if (!initial) operation.current = crypto.randomUUID(); setInvalid(''); }
  function submit() {
    let bodyTemplate: unknown;
    try { if (template.trim()) bodyTemplate = JSON.parse(template); }
    catch { setInvalid('Enter a JSON request body.'); return; }
    let additional: Record<string, string> = {};
    try {
      if (extraHeaders.trim()) {
        const parsed = JSON.parse(extraHeaders);
        if (!parsed || Array.isArray(parsed) || typeof parsed !== 'object' || Object.values(parsed).some(value => typeof value !== 'string')) throw new Error();
        additional = parsed;
      }
    } catch { setInvalid('Enter additional headers as a JSON object with text values.'); return; }
    const headers = authentication === 'none' ? {} : { [authentication === 'bearer' ? 'Authorization' : header]: authentication === 'bearer' ? `Bearer ${key}` : key };
    onSave({ name, url, headers: { ...additional, ...headers }, ...(bodyTemplate === undefined ? {} : { bodyTemplate }), ...(signingSecret ? { signingSecret } : {}) }, operation.current);
  }
  const message = invalid || error;
  return <form className={formClass} aria-label={initial ? `Replace ${initial.name}` : "New API destination"} aria-describedby={message ? 'destination-error' : undefined}
    onSubmit={event => { event.preventDefault(); submit(); }}>
    {initial && <p className="text-sm text-muted-foreground">Enter the replacement URL and credentials. Saved credentials are kept private.</p>}
    <Field label="Name"><Input required autoFocus maxLength={100} value={name} disabled={busy} onChange={event => { changed(); setName(event.target.value); }} /></Field>
    <Field label="Webhook URL"><Input type="url" required placeholder="https://" maxLength={2048} value={url} disabled={busy} autoComplete="off" onChange={event => { changed(); setUrl(event.target.value); }} /></Field>
    <Choice label="Authentication" value={authentication} disabled={busy} items={[{ id: 'bearer', name: 'Bearer token' }, { id: 'header', name: 'API key header' }, { id: 'none', name: 'None' }]}
      onValueChange={value => { changed(); setAuthentication(value); }} />
    {authentication === 'header' && <Field label="Header name"><Input required value={header} maxLength={128} disabled={busy} onChange={event => { changed(); setHeader(event.target.value); }} /></Field>}
    {authentication !== 'none' && <Field label={authentication === 'bearer' ? 'Token' : 'API key'}><Input type="password" required maxLength={4096} value={key} disabled={busy} autoComplete="new-password" onChange={event => { changed(); setKey(event.target.value); }} /></Field>}
    <Field label="Additional headers (optional JSON)"><textarea aria-label="Additional headers (optional JSON)" rows={2} className="rounded-lg border border-input bg-surface-control p-2 text-sm"
      value={extraHeaders} disabled={busy} maxLength={8192} spellCheck={false} autoComplete="off" onChange={event => { changed(); setExtraHeaders(event.target.value); }} /></Field>
    <Field label="Request body (optional JSON)"><textarea aria-label="Request body (optional JSON)" rows={4} className="rounded-lg border border-input bg-surface-control p-2 text-sm"
      value={template} disabled={busy} maxLength={16384} spellCheck={false} placeholder={'{"text":"{{summary}}"}'} onChange={event => { changed(); setTemplate(event.target.value); }} /></Field>
    <p className="text-sm text-muted-foreground">Leave empty to send the alert event. Templates support {'{{summary}}, {{event}}, {{alert}}, {{value}}, and {{status}}'}.</p>
    <Field label="Signing secret (optional)"><Input type="password" value={signingSecret} disabled={busy} maxLength={4096} autoComplete="new-password" onChange={event => { changed(); setSigningSecret(event.target.value); }} /></Field>
    {message && <p id="destination-error" role="alert" className="text-sm text-destructive">{message}</p>}
    <SettingsActions><Button type="submit" disabled={busy}>{busy ? 'Saving…' : initial ? 'Replace destination' : 'Save destination'}</Button></SettingsActions>
  </form>;
}
