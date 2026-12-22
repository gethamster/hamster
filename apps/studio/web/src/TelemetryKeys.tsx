import { useEffect, useState } from 'react';
import { ExternalLink } from 'lucide-react';
import { post, request } from './api';
import { Button, buttonVariants } from './components/ui/button';
import { CopyValue } from './components/CopyValue';
import { runAction } from './run-action';

type PendingKey = {
  id: string; name: string; environment: string; host?: string | null;
  hostPage?: { label?: string | null; url: string } | null;
  key: string; headerLine: string; expiresAt: string;
};

/**
 * Keys an admin created with Set it up in Slack, shown only to that admin until they store
 * them or 24 hours pass. The page is the only place the key appears.
 */
export function TelemetryKeys({ base }: { base: string }) {
  const [items, setItems] = useState<PendingKey[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  useEffect(() => {
    const abort = new AbortController();
    setItems([]);
    request<{ items: PendingKey[] }>(`${base}/keys`, { signal: abort.signal })
      .then(result => { if (!abort.signal.aborted) setItems(result.items); })
      // Members without manage_access are refused: they have no keys here.
      .catch(() => {});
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
  if (!items.length) return null;
  return <div className="grid min-w-0 gap-3" aria-label="Sending keys to store">
    {items.map(item => <div key={item.id} className="grid min-w-0 gap-2 rounded-lg border p-3">
      <p className="text-sm font-medium">Sending key for {item.name} ({item.environment})</p>
      <CopyValue value={item.key} secret label="Sending key" toastId={`telemetry:key:${item.id}`} />
      <CopyValue value={item.headerLine} displayValue="Copy header line" label="Header line" toastId={`telemetry:header:${item.id}`} />
      <p className="text-xs text-muted-foreground">Only you can see this key, until you store it or {new Date(item.expiresAt).toLocaleString()}. Lost it? Revoke the application and set it up again.</p>
      <div className="flex flex-wrap gap-2">
        {item.hostPage && <a className={buttonVariants({ size: 'sm', variant: 'secondary' })} href={item.hostPage.url} target="_blank" rel="noreferrer noopener">
          {item.hostPage.label ?? `Open ${item.host}`}<ExternalLink size={14} aria-hidden="true" /></a>}
        <Button size="sm" disabled={busy === item.id} onClick={() => void stored(item)}>I have stored it</Button>
      </div>
    </div>)}
  </div>;
}
