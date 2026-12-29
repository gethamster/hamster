import { useEffect, useState } from 'react';
import { ExternalLink } from 'lucide-react';
import { post, request } from './api';
import { isAccessRefusal, userMessage } from './api-errors.mjs';
import { Button, buttonVariants } from './components/ui/button';
import { ConfirmInline } from './components/ConfirmInline';
import { CopyValue } from './components/CopyValue';
import { runAction } from './run-action';
import { dateAndTime } from './reader-dates.mjs';

/** An `unreadable` token is stored but does not open, so it comes without `key` and `headerLine`. */
type PendingKey = {
  id: string; credentialId: string; name: string; environment: string; host?: string | null;
  hostPage?: { label?: string | null; url: string } | null; expiresAt: string;
} & ({ unreadable: true } | { unreadable?: false; key: string; headerLine: string });

/**
 * Keys an admin created with Set it up in Slack, shown only to that admin until they store
 * them or 24 hours pass. The page is the only place the key appears. `onReplace` creates a new
 * token for an application whose token does not open, ends the old one, and tells whether both worked.
 */
export function TelemetryKeys({ base, replaceDisabled, onReplace }: { base: string; replaceDisabled: boolean; onReplace: (item: PendingKey) => Promise<boolean> }) {
  const [items, setItems] = useState<PendingKey[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [replacing, setReplacing] = useState<string | null>(null);
  const [error, setError] = useState('');
  useEffect(() => {
    const abort = new AbortController();
    setItems([]); setReplacing(null); setError('');
    request<{ items: PendingKey[] }>(`${base}/keys`, { signal: abort.signal })
      .then(result => { if (!abort.signal.aborted) setItems(result.items); })
      // Members without manage_access are refused: they have no keys here.
      .catch(failure => { if (!abort.signal.aborted && !isAccessRefusal(failure)) setError(userMessage(failure)); });
    return () => abort.abort();
  }, [base]);
  async function stored(item: PendingKey) {
    setBusy(item.id);
    await runAction(async () => {
      await post(`${base}/keys/${encodeURIComponent(item.id)}/stored`, {});
      setItems(previous => previous.filter(row => row.id !== item.id));
    }, { toastId: `telemetry:key-stored:${item.id}` });
    setBusy(null);
  }
  async function replace(item: PendingKey) {
    setBusy(item.id);
    if (await onReplace(item)) setItems(previous => previous.filter(row => row.id !== item.id));
    setBusy(null); setReplacing(null);
  }
  if (error) return <p role="alert" className="text-sm text-destructive">{error}</p>;
  if (!items.length) return null;
  return <div className="grid min-w-0 gap-3" aria-label="Tokens to store">
    {items.map(item => <div key={item.id} className="grid min-w-0 gap-2 rounded-lg border p-3">
      <p className="text-sm font-medium">Token for {item.name} ({item.environment})</p>
      {item.unreadable ? <p role="alert" className="text-sm text-destructive">Hamster cannot open this token. If you have not stored it yet, create a new one.</p> : <>
      <CopyValue value={item.key} secret label="Token" toastId={`telemetry:key:${item.id}`} />
      <CopyValue value={item.headerLine} displayValue="Copy header line" label="Header line" toastId={`telemetry:header:${item.id}`} />
      <p className="text-xs text-muted-foreground">Only you can see this token, until you store it or {dateAndTime(item.expiresAt)}. Lost it? Revoke the application and set it up again.</p></>}
      <div className="flex flex-wrap gap-2">
        {item.unreadable && <Button size="sm" disabled={replaceDisabled || busy === item.id} aria-expanded={replacing === item.id} onClick={() => setReplacing(replacing === item.id ? null : item.id)}>Create a new token</Button>}
        {!item.unreadable && item.hostPage && <a className={buttonVariants({ size: 'sm', variant: 'secondary' })} href={item.hostPage.url} target="_blank" rel="noreferrer noopener">
          {item.hostPage.label ?? `Open ${item.host}`}<ExternalLink size={14} aria-hidden="true" /></a>}
        <Button size="sm" variant={item.unreadable ? 'secondary' : 'default'} disabled={busy === item.id} onClick={() => void stored(item)}>I have stored it</Button>
      </div>
      {replacing === item.id && <ConfirmInline label={`Create a new token for ${item.name}`} message={`Create a new token for ${item.name}? The old token stops working.`} confirmLabel="Create and end the old one"
        busy={replaceDisabled || busy === item.id} onConfirm={() => void replace(item)} onCancel={() => setReplacing(null)} />}
    </div>)}
  </div>;
}
